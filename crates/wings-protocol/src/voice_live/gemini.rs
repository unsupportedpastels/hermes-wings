//! Gemini Live. Ports Desktop `lib/gemini-live.ts`.

use std::collections::HashSet;

use serde_json::{Value, json};

use super::leaks::Leaks;
use super::session::{Grant, History, Mint};
use super::sound::Playback;
use super::tools::handoff;
use super::wire::Incoming;
use super::{
    End, Event, Fragment, Mouth, Ms, Out, Speaker, Transcript, chunks, clip, progress_instruction,
    squash, wrap_up_instruction,
};

const SETUP_MS: Ms = 15_000;
const ATTEMPTS: u64 = 4;
const RETRY_MS: Ms = 600;
/// A connection must stay live this long before a later drop resets the flap counter.
const STABLE_MS: Ms = 30_000;
/// How long an announced end waits for the voice to finish.
const MOVE_MS: Ms = 4_000;
const USER_IDLE_MS: Ms = 2_500;
const USER_WAIT_MS: Ms = 8_000;
const REPLY_START_MS: Ms = 3_000;
const QUIET_AFTER_VOICE_MS: Ms = 600;
const QUIET_AFTER_USER_MS: Ms = 900;
const CONFIRM_MS: Ms = 1_500;
const NOTE_CHARS: usize = 1_400;
const FALLBACK_MODEL: &str = "gemini-2.5-flash-native-audio-latest";
const STALE: &str = "[Task status] Stop reading that result: it was produced before the user's \
    latest change and does not include it. Never say it was updated. The updated result follows \
    when Hermes finishes.";

#[derive(Debug)]
struct Notice {
    text: String,
    over_user: bool,
    /// Context to know, which asks for no words.
    silent: bool,
    relayed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Connecting,
    Live,
    /// The connection was lost or is being replaced; the number counts the attempts.
    Again(u64),
    Over,
}

#[derive(Debug)]
pub struct Gemini {
    phase: Phase,
    seed: History,
    model: String,
    voice: String,
    greeting: String,
    greeted: bool,
    resume: Option<String>,
    /// Steps taken against an exhausted quota: without search, then with a smaller model.
    quota_step: u8,
    heard_voice: bool,
    deadline: Option<Ms>,
    retry_at: Option<Ms>,
    move_by: Option<Ms>,
    out: Vec<Out>,
    transcript: Transcript,
    leaks: Leaks,
    playback: Playback,
    speaking: bool,
    unsilence_at: Option<Ms>,
    turn_open: bool,
    muted: bool,
    user_speaking_until: Option<Ms>,
    user_voice_at: Option<Ms>,
    voice_at: Option<Ms>,
    notices: Vec<Notice>,
    notices_since: Ms,
    /// The voice is reading Hermes' words, since when, and whether only sound is left of it.
    relaying: bool,
    relayed_at: Ms,
    relay_playing: bool,
    reply_pending: bool,
    withdrawn: HashSet<String>,
    live_since: Ms,
    flaps: u64,
}

fn is_quota(why: &str) -> bool {
    let why = why.to_lowercase();
    [
        "quota",
        "rate limit",
        "resource_exhausted",
        "resource exhausted",
        "billing",
    ]
    .iter()
    .any(|w| why.contains(w))
}

/// Why Google closed the call, for the user, and whether trying again is pointless.
fn close_reason(code: u16, reason: &str) -> (String, bool) {
    let reason = squash(reason);
    let lower = reason.to_lowercase();
    if is_quota(&reason) {
        let text = "This Gemini key is out of quota for this model. Pick another Live model or \
                    check billing at aistudio.google.com.";
        return (text.to_owned(), true);
    }
    let access = ["api key", "permission", "auth", "token"];
    let text = if code == 1008 && access.iter().any(|w| lower.contains(w)) {
        format!("Gemini rejected the key or token: {reason}")
    } else if reason.is_empty() {
        "Gemini closed the call.".to_owned()
    } else {
        format!("Gemini closed the call: {reason}")
    };
    (text, matches!(code, 1007 | 1008))
}

impl Gemini {
    pub fn new(seed: History) -> Self {
        Self {
            phase: Phase::Connecting,
            seed,
            model: String::new(),
            voice: String::new(),
            greeting: String::new(),
            greeted: false,
            resume: None,
            quota_step: 0,
            heard_voice: false,
            deadline: None,
            retry_at: None,
            move_by: None,
            out: Vec::new(),
            transcript: Transcript::default(),
            leaks: Leaks::default(),
            playback: Playback::default(),
            speaking: false,
            unsilence_at: None,
            turn_open: false,
            muted: false,
            user_speaking_until: None,
            user_voice_at: None,
            voice_at: None,
            notices: Vec::new(),
            notices_since: 0,
            relaying: false,
            relayed_at: 0,
            relay_playing: false,
            reply_pending: false,
            withdrawn: HashSet::new(),
            live_since: 0,
            flaps: 0,
        }
    }

    fn event(&mut self, event: Event) {
        self.out.push(Out::Event(event));
    }

    fn send(&mut self, message: Value) {
        if self.phase == Phase::Live {
            self.out.push(Out::Send(message));
        }
    }

    fn end(&mut self, end: End) {
        if self.phase != Phase::Over {
            self.phase = Phase::Over;
            self.out.push(Out::StopSound);
            self.out.push(Out::Ended(end));
        }
    }

    fn mint(&mut self) {
        let window = History::of_call(&self.transcript.window());
        let history = if window.is_empty() {
            self.seed.clone()
        } else {
            window
        };
        let some = |text: &str| (!text.is_empty()).then(|| text.to_owned());
        let model = if self.quota_step >= 2 {
            some(FALLBACK_MODEL)
        } else {
            some(&self.model)
        };
        self.deadline = None;
        self.out.push(Out::Reconnect(Mint {
            history,
            resume: self.resume.clone(),
            model,
            voice: some(&self.voice),
            no_search: self.quota_step > 0,
        }));
    }

    /// Another way around an exhausted quota, while nothing has been said yet.
    fn around_quota(&mut self) -> bool {
        let last = self.model == FALLBACK_MODEL;
        if self.heard_voice || self.quota_step >= 2 || (self.quota_step == 1 && last) {
            return false;
        }
        self.quota_step += 1;
        true
    }

    fn reconnect(&mut self, now: Ms) {
        if self.phase != Phase::Live {
            return;
        }
        self.phase = Phase::Again(1);
        self.move_by = None;
        self.turn_open = false;
        self.reply_pending = false;
        self.relaying = false;
        self.set_user_speaking(false, now);
        self.flush(now);
        self.event(Event::Reconnected);
        self.mint();
    }

    /// A connection attempt did not work out.
    fn failed(&mut self, why: String, now: Ms) {
        self.deadline = None;
        match self.phase {
            Phase::Connecting => {
                if is_quota(&why) && self.around_quota() {
                    self.mint();
                } else {
                    self.end(End::Refused(why));
                }
            }
            Phase::Again(n) => {
                // The handle may be what failed: go on from the words of the call instead.
                self.resume = None;
                if n >= ATTEMPTS {
                    self.end(End::ConnectionLost);
                } else {
                    self.phase = Phase::Again(n + 1);
                    self.retry_at = Some(now + RETRY_MS * n);
                }
            }
            Phase::Live | Phase::Over => {}
        }
    }

    fn report_speaking(&mut self, now: Ms) {
        let speaking = self.playback.active(now);
        if speaking != self.speaking {
            self.speaking = speaking;
            self.relay_playing &= speaking;
            self.event(Event::Speaking(speaking));
        }
    }

    fn flush(&mut self, now: Ms) {
        let hushed = self.unsilence_at.take().is_some();
        self.playback.interrupt(now);
        self.relay_playing = false;
        self.out.push(Out::StopSound);
        if hushed {
            self.out.push(Out::Hush(false));
        }
        self.report_speaking(now);
    }

    fn set_user_speaking(&mut self, speaking: bool, now: Ms) {
        if self.user_speaking_until.is_some() != speaking {
            self.event(Event::UserSpeaking(speaking));
        }
        self.user_speaking_until = speaking.then_some(now + USER_IDLE_MS);
    }

    fn heard(&mut self, speaker: Speaker, text: &str, now: Ms) {
        if text.is_empty() {
            return;
        }
        let fragment = self.transcript.push(Fragment {
            id: 0,
            speaker,
            text: text.to_owned(),
            start: now,
            end: now,
            item: None,
            relayed: speaker == Speaker::Voice && self.relaying,
        });
        self.event(Event::Said(fragment));
    }

    fn tool(&mut self, call: &Value) {
        let text = |key: &str| call[key].as_str().unwrap_or_default();
        let (id, name) = (text("id"), text("name"));
        if self.withdrawn.remove(id) {
            return;
        }
        let known = handoff(name, &call["args"]);
        // Silent: otherwise the model fills a turn of its own with a guess at the result.
        let answer = known.as_ref().map_or_else(
            || {
                let error = format!("Unknown tool: {name}");
                json!({"id": id, "name": name, "response": {"error": error}})
            },
            |(_, _, status)| {
                json!({"id": id, "name": name, "response": status, "scheduling": "SILENT"})
            },
        );
        self.send(json!({"toolResponse": {"functionResponses": [answer]}}));
        if let Some((action, request, _)) = known {
            let settled = false;
            self.event(Event::Handoff {
                action,
                request,
                settled,
            });
        }
    }

    fn content(&mut self, message: &Incoming, now: Ms) {
        let content = &message.json["serverContent"];
        let interrupted = content["interrupted"] == true;
        let complete = content["turnComplete"] == true;
        let speaks = content["modelTurn"]["parts"].is_array();
        if interrupted {
            self.flush(now);
            self.turn_open = false;
            self.relaying = false;
            self.leaks = Leaks::default();
        }
        let input = &content["inputTranscription"];
        if let Some(text) = input["text"].as_str()
            && !text.is_empty()
        {
            // Google transcribes late: only words said since the reading began end it.
            if self.user_voice_at.is_some_and(|at| at > self.relayed_at) {
                self.relaying = false;
            }
            self.set_user_speaking(input["finished"] != true, now);
            self.heard(Speaker::User, text, now);
        } else if input["finished"] == true {
            self.set_user_speaking(false, now);
        }
        if interrupted || complete || speaks {
            self.reply_pending = false;
        }
        if speaks {
            self.turn_open = true;
            self.set_user_speaking(false, now);
            if self.playback.play("", 0, message.sound.len(), now) {
                self.heard_voice = true;
                self.voice_at = Some(now);
                self.out.push(Out::Sound(message.sound.clone()));
                self.report_speaking(now);
            }
        }
        let mut said = String::new();
        if let Some(text) = content["outputTranscription"]["text"].as_str() {
            said = self.leaks.push(text, !message.sound.is_empty());
        }
        if complete {
            said.push_str(&self.leaks.end());
        }
        self.heard(Speaker::Voice, &said, now);
        if complete {
            self.relay_playing = self.relaying && self.playback.active(now);
            self.relaying = false;
            self.turn_open = false;
            self.set_user_speaking(false, now);
        }
    }

    fn queue(&mut self, notice: Notice, now: Ms) {
        if self.phase == Phase::Over || notice.text.is_empty() {
            return;
        }
        if self.notices.is_empty() {
            self.notices_since = now;
        }
        if notice.silent {
            self.notices.retain(|n| !n.silent);
        }
        self.notices.push(notice);
        self.tell(now);
    }

    fn instruct(&mut self, text: &str, relayed: bool, now: Ms) {
        let text = squash(text);
        let notice = Notice {
            text: format!("[System] {}", clip(&text, NOTE_CHARS)),
            over_user: true,
            silent: false,
            relayed,
        };
        self.queue(notice, now);
    }

    /// Hands over what waits, at a quiet moment.
    fn tell(&mut self, now: Ms) {
        if self.phase != Phase::Live || self.notices.is_empty() {
            return;
        }
        let since = |at: Option<Ms>| at.map_or(Ms::MAX, |at| now.saturating_sub(at));
        let starting = self.reply_pending && now < self.relayed_at + REPLY_START_MS;
        let voice_busy = starting
            || self.turn_open
            || self.playback.active(now)
            || since(self.voice_at) < QUIET_AFTER_VOICE_MS;
        let user_busy = !self.notices.iter().any(|n| n.over_user)
            && now < self.notices_since + USER_WAIT_MS
            && (self.user_speaking_until.is_some()
                || since(self.user_voice_at) < QUIET_AFTER_USER_MS);
        if voice_busy || user_busy {
            return;
        }
        let notices = std::mem::take(&mut self.notices);
        let join = |silent: bool, gap: &str| {
            let texts = notices.iter().filter(|n| n.silent == silent);
            texts.map(|n| n.text.as_str()).collect::<Vec<_>>().join(gap)
        };
        let context = join(true, "\n");
        if !context.is_empty() {
            self.context(&context);
        }
        let text = join(false, "\n\n");
        if !text.is_empty() {
            self.relaying = notices.iter().any(|n| n.relayed);
            self.relayed_at = now;
            self.reply_pending = true;
            self.send(json!({"realtimeInput": {"text": text}}));
        }
    }

    /// Adds to what the model knows without asking for an answer.
    fn context(&mut self, text: &str) {
        let turn = json!({"role": "user", "parts": [{"text": text}]});
        self.send(json!({"clientContent": {"turnComplete": false, "turns": [turn]}}));
    }

    fn move_on(&mut self, now: Ms) {
        let quiet = !self.turn_open && !self.playback.active(now);
        if self.move_by.is_some_and(|by| quiet || now >= by) {
            self.reconnect(now);
        }
    }
}

impl Mouth for Gemini {
    fn granted(&mut self, grant: &Grant, now: Ms) {
        self.model.clone_from(&grant.model);
        self.voice.clone_from(&grant.voice);
        self.greeting.clone_from(&grant.greeting);
        self.deadline = Some(now + SETUP_MS);
        self.leaks = Leaks::default();
    }

    fn refused(&mut self, why: String, now: Ms) {
        self.failed(why, now);
    }

    fn opened(&mut self, _: Ms) {
        let model = if self.model.starts_with("models/") {
            self.model.clone()
        } else {
            format!("models/{}", self.model)
        };
        self.out.push(Out::Send(json!({"setup": {"model": model}})));
    }

    fn message(&mut self, message: Incoming, now: Ms) {
        if self.phase == Phase::Over {
            return;
        }
        let json = &message.json;
        if json["setupComplete"].is_object() && self.phase != Phase::Live {
            self.phase = Phase::Live;
            self.live_since = now;
            self.deadline = None;
            if !self.greeting.is_empty() && !std::mem::replace(&mut self.greeted, true) {
                let line = format!(
                    "The call just connected. Greet the user now with one short line in your own \
                     words, like \"{}\", then listen.",
                    self.greeting
                );
                self.instruct(&line, false, now);
            }
        }
        let update = &json["sessionResumptionUpdate"];
        if update["resumable"] == true
            && let Some(handle) = update["newHandle"].as_str().filter(|h| !h.is_empty())
        {
            self.resume = Some(handle.to_owned());
        }
        if json["goAway"].is_object() {
            self.move_by.get_or_insert(now + MOVE_MS);
        }
        let ids = json["toolCallCancellation"]["ids"].as_array();
        let ids = ids.into_iter().flatten().filter_map(Value::as_str);
        self.withdrawn.extend(ids.map(str::to_owned));
        let calls = json["toolCall"]["functionCalls"].as_array();
        for call in calls.into_iter().flatten() {
            self.tool(call);
        }
        if json["serverContent"].is_object() {
            self.content(&message, now);
        }
        self.move_on(now);
        self.tell(now);
    }

    fn closed(&mut self, code: u16, reason: &str, now: Ms) {
        let (why, pointless) = close_reason(code, reason);
        if self.phase != Phase::Live {
            let quiet = reason.trim().is_empty();
            let silent = "Gemini closed the call during setup.".to_owned();
            // The provider's own words decide about the quota, not our sentence.
            self.failed(if quiet { silent } else { why }, now);
        } else if is_quota(reason) && self.around_quota() {
            self.resume = None;
            self.reconnect(now);
        } else if pointless {
            self.end(End::Refused(why));
        } else {
            if now.saturating_sub(self.live_since) >= STABLE_MS {
                self.flaps = 0;
            } else {
                self.flaps += 1;
                if self.flaps >= ATTEMPTS {
                    self.end(End::ConnectionLost);
                    return;
                }
            }
            self.reconnect(now);
        }
    }

    fn tick(&mut self, now: Ms) {
        if self.deadline.is_some_and(|at| now >= at) {
            self.failed("Gemini did not answer the call setup in time.".into(), now);
        }
        if self.retry_at.is_some_and(|at| now >= at) {
            self.retry_at = None;
            self.mint();
        }
        if self.unsilence_at.is_some_and(|at| now >= at) {
            self.unsilence_at = None;
            if self.playback.unsilence() {
                self.out.push(Out::Hush(false));
            }
        }
        if self.user_speaking_until.is_some_and(|at| now >= at) {
            self.set_user_speaking(false, now);
        }
        self.report_speaking(now);
        self.move_on(now);
        self.tell(now);
    }

    fn talk_over(&mut self, now: Ms) {
        if self.playback.silence(now) {
            self.unsilence_at = Some(now + CONFIRM_MS);
            self.out.push(Out::Hush(true));
        }
    }

    fn user_voice(&mut self, now: Ms) {
        self.user_voice_at = Some(now);
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        if muted {
            self.send(json!({"realtimeInput": {"audioStreamEnd": true}}));
        }
    }

    fn takes_audio(&self) -> bool {
        self.phase == Phase::Live && !self.muted
    }

    fn speak(&mut self, text: &str, now: Ms) {
        for chunk in chunks(text) {
            let notice = Notice {
                text: format!("[Task result] {chunk}"),
                over_user: false,
                silent: false,
                relayed: true,
            };
            self.queue(notice, now);
        }
    }

    fn think(&mut self, note: &str, now: Ms) {
        let note = squash(note);
        if !note.is_empty() {
            let notice = Notice {
                text: format!("[Task status] {}", clip(&note, NOTE_CHARS)),
                over_user: false,
                silent: true,
                relayed: false,
            };
            self.queue(notice, now);
        }
    }

    fn progress(&mut self, note: Option<&str>, now: Ms) {
        self.instruct(&progress_instruction(note), false, now);
    }

    fn wrap_up(&mut self, answer: &str, more_items: usize, now: Ms) {
        self.instruct(&wrap_up_instruction(answer, more_items), true, now);
    }

    fn drop_reply(&mut self, now: Ms) {
        self.notices.retain(|n| !n.relayed);
        let reading = self.relaying && (self.turn_open || self.reply_pending);
        if reading || self.relay_playing {
            self.relaying = false;
            self.reply_pending = false;
            self.flush(now);
            self.context(STALE);
        }
    }

    fn take(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }
}

#[cfg(test)]
#[path = "gemini_tests.rs"]
mod tests;
