//! Grok Voice and ElevenLabs Realtime: OpenAI-Realtime-shaped messages. Ports Desktop
//! `lib/realtime-socket-live.ts` and `lib/realtime-socket-vendors.ts`.

use std::collections::VecDeque;

use serde_json::{Value, json};

use super::session::{Engine, Grant};
use super::sound::{PER_MS, Playback, heard_prefix};
use super::tools::{Call, Calls, handoff};
use super::turns::{Kind, Turn, Turns};
use super::wire::Incoming;
use super::{
    End, Event, Fragment, Mouth, Ms, Out, Speaker, Transcript, chunks, progress_instruction,
    squash, wrap_up_instruction,
};

const CONNECT_MS: Ms = 15_000;
/// A hand-off said in fewer words than this gets a turn to say it.
const ACKNOWLEDGED_WORDS: usize = 2;
/// A silenced voice comes back when the server does not call it speech by then.
const CONFIRM_MS: Ms = 1_500;
const ITEMS_KEPT: usize = 8;
const SEEN_ITEMS: usize = 64;
/// ElevenLabs closes a socket without messages after a minute.
const KEEP_ALIVE_MS: Ms = 45_000;
/// ElevenLabs ends a call after ten minutes; a close this near to it is that end.
const LIMIT_MS: Ms = 595_000;

/// Text of ours on the user's channel, which nothing inside it can leave.
fn tagged(text: &str) -> String {
    let (mut out, mut rest) = (String::from("<system>"), text);
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let tag = ["<system>", "</system>"].into_iter().find(|tag| {
            rest.get(..tag.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(tag))
        });
        let taken = tag.map_or(1, |tag| tag.len() - 1);
        out.push_str(&rest[..taken]);
        if tag.is_some() {
            out.push('\u{200b}');
        }
        rest = &rest[taken..];
    }
    out + rest + "</system>"
}

fn message(role: &str, text: &str) -> Value {
    let content = json!([{"type": "input_text", "text": text}]);
    json!({"type": "conversation.item.create",
           "item": {"type": "message", "role": role, "content": content}})
}

fn remember(seen: &mut VecDeque<String>, id: &str) {
    if id.is_empty() || seen.iter().any(|s| s == id) {
        return;
    }
    if seen.len() >= SEEN_ITEMS {
        seen.pop_front();
    }
    seen.push_back(id.to_owned());
}

#[derive(Debug)]
struct Spoken {
    item: String,
    text: String,
    samples: u64,
}

#[derive(Debug)]
pub struct Realtime {
    engine: Engine,
    setup: Value,
    greeting: String,
    out: Vec<Out>,
    transcript: Transcript,
    turns: Turns,
    calls: Calls,
    playback: Playback,
    spoken: Vec<Spoken>,
    assistant_items: VecDeque<String>,
    user_items: VecDeque<String>,
    started: Ms,
    connect_by: Option<Ms>,
    open: bool,
    ready: bool,
    over: bool,
    muted: bool,
    speaking: bool,
    /// The user spoke and the words are not here yet.
    words_pending: bool,
    user_since: Option<Ms>,
    unsilence_at: Option<Ms>,
    last_sent: Ms,
}

impl Realtime {
    pub fn new(engine: Engine, now: Ms) -> Self {
        Self {
            engine,
            setup: Value::Null,
            greeting: String::new(),
            out: Vec::new(),
            transcript: Transcript::default(),
            turns: Turns::default(),
            calls: Calls::default(),
            playback: Playback::default(),
            spoken: Vec::new(),
            assistant_items: VecDeque::new(),
            user_items: VecDeque::new(),
            started: now,
            connect_by: None,
            open: false,
            ready: false,
            over: false,
            muted: false,
            speaking: false,
            words_pending: false,
            user_since: None,
            unsilence_at: None,
            last_sent: now,
        }
    }

    fn event(&mut self, event: Event) {
        self.out.push(Out::Event(event));
    }

    fn send(&mut self, message: Value, now: Ms) {
        self.last_sent = now;
        self.out.push(Out::Send(message));
    }

    fn end(&mut self, end: End) {
        if !std::mem::replace(&mut self.over, true) {
            self.out.push(Out::StopSound);
            self.out.push(Out::Ended(end));
        }
    }

    fn note(&mut self, text: &str, now: Ms) {
        let note = if self.engine == Engine::ElevenLabs {
            message("user", &tagged(text))
        } else {
            message("system", text)
        };
        self.send(note, now);
    }

    fn say(&mut self, text: &str, now: Ms) {
        if self.engine == Engine::ElevenLabs {
            let line = format!("Say this to the user now, word for word, then stop: {text}");
            self.send(message("user", &tagged(&line)), now);
            self.send(json!({"type": "response.create"}), now);
            return;
        }
        let content = json!([{"type": "output_text", "text": text}]);
        let item = json!({"type": "force_message", "role": "assistant", "interruptible": true,
                          "content": content});
        self.send(
            json!({"type": "conversation.item.create", "item": item}),
            now,
        );
    }

    fn run_turns(&mut self, now: Ms) {
        for turn in self.turns.take() {
            match turn {
                Turn::Say(text) => self.say(&text, now),
                Turn::Respond(note) => {
                    if let Some(note) = note {
                        self.note(&note, now);
                    }
                    self.send(json!({"type": "response.create"}), now);
                }
            }
        }
    }

    fn spoken(&mut self, item: &str) -> &mut Spoken {
        let at = self.spoken.iter().position(|s| s.item == item);
        let at = at.unwrap_or_else(|| {
            if self.spoken.len() >= ITEMS_KEPT {
                self.spoken.remove(0);
            }
            self.spoken.push(Spoken {
                item: item.to_owned(),
                text: String::new(),
                samples: 0,
            });
            self.spoken.len() - 1
        });
        &mut self.spoken[at]
    }

    fn heard(
        &mut self,
        speaker: Speaker,
        text: &str,
        start: Ms,
        relayed: bool,
        item: &str,
        now: Ms,
    ) {
        if text.is_empty() {
            return;
        }
        let gap = if speaker == Speaker::User { " " } else { "" };
        let fragment = self.transcript.push(Fragment {
            id: 0,
            speaker,
            text: format!("{text}{gap}"),
            start,
            end: now,
            item: (!item.is_empty()).then(|| item.to_owned()),
            relayed,
        });
        self.event(Event::Said(fragment));
    }

    fn sound(&mut self, message: &Incoming, now: Ms) {
        let item = message.json["item_id"].as_str().unwrap_or_default();
        if !item.is_empty() {
            remember(&mut self.assistant_items, item);
            self.spoken(item).samples += message.sound.len() as u64;
        }
        let content = message.json["content_index"].as_u64().unwrap_or(0);
        if self.playback.play(item, content, message.sound.len(), now) {
            self.out.push(Out::Sound(message.sound.clone()));
            self.report_speaking(now);
        }
    }

    fn report_speaking(&mut self, now: Ms) {
        let speaking = self.playback.active(now);
        if speaking != self.speaking {
            self.speaking = speaking;
            self.event(Event::Speaking(speaking));
        }
    }

    fn unsilence(&mut self) {
        self.unsilence_at = None;
        if self.playback.unsilence() {
            self.out.push(Out::Hush(false));
        }
    }

    fn user_started(&mut self, now: Ms) {
        self.words_pending = true;
        self.user_since = Some(now);
        self.turns.user_started();
        let hushed = self.unsilence_at.take().is_some();
        for cut in self.playback.interrupt(now) {
            // The model keeps only what the user heard.
            let truncate = json!({"type": "conversation.item.truncate", "item_id": cut.item,
                                  "content_index": cut.content, "audio_end_ms": cut.heard});
            self.send(truncate, now);
            if let Some(s) = self.spoken.iter().find(|s| s.item == cut.item) {
                let heard = heard_prefix(&s.text, cut.heard, s.samples / PER_MS);
                self.event(Event::Cut {
                    item: cut.item,
                    heard,
                });
            }
        }
        self.out.push(Out::StopSound);
        if hushed {
            self.out.push(Out::Hush(false));
        }
        self.report_speaking(now);
        self.event(Event::UserSpeaking(true));
    }

    fn tool(&mut self, call: &Call, now: Ms) {
        let known = handoff(&call.name, &call.args);
        let output = known.as_ref().map_or_else(
            || json!({"error": format!("Unknown tool: {}", call.name)}),
            |(_, _, output)| output.clone(),
        );
        let item = json!({"type": "function_call_output", "call_id": call.id,
                          "output": output.to_string()});
        self.send(
            json!({"type": "conversation.item.create", "item": item}),
            now,
        );
        let Some((action, request, _)) = known else {
            return;
        };
        if self.turns.words() < ACKNOWLEDGED_WORDS {
            self.turns.request(Kind::Progress, None, now);
        }
        let settled = !self.words_pending;
        self.event(Event::Handoff {
            action,
            request,
            settled,
        });
    }
}

fn error_text(event: &Value, vendor: &str) -> String {
    let error = &event["error"];
    let known = [&error["message"], error, &event["message"]];
    let text = known.into_iter().find_map(Value::as_str).map(squash);
    text.filter(|t| !t.is_empty())
        .unwrap_or_else(|| format!("{vendor} reported an error."))
}

impl Mouth for Realtime {
    fn granted(&mut self, grant: &Grant, now: Ms) {
        self.setup = grant.setup.clone();
        self.greeting.clone_from(&grant.greeting);
        self.connect_by = Some(now + CONNECT_MS);
    }

    fn refused(&mut self, why: String, _: Ms) {
        self.end(End::Refused(why));
    }

    fn opened(&mut self, now: Ms) {
        self.open = true;
        let setup = std::mem::take(&mut self.setup);
        self.send(setup, now);
    }

    fn message(&mut self, message: Incoming, now: Ms) {
        if self.over {
            return;
        }
        let event = &message.json;
        let text = |key: &str| event[key].as_str().unwrap_or_default();
        match text("type") {
            "session.updated" => {
                if !std::mem::replace(&mut self.ready, true) {
                    self.connect_by = None;
                    let greeting = std::mem::take(&mut self.greeting);
                    self.turns.speak(&greeting, false, now);
                }
            }
            "conversation.item.input_audio_transcription.completed"
                if matches!(text("status"), "" | "completed") =>
            {
                self.words_pending = false;
                let item = text("item_id");
                let role = event["role"]
                    .as_str()
                    .or_else(|| event["item"]["role"].as_str())
                    .unwrap_or_default();
                let transcript = text("transcript");
                let bad_role = !role.is_empty() && role != "user";
                let seen_before = !item.is_empty()
                    && (self.assistant_items.iter().any(|s| s == item)
                        || self.user_items.iter().any(|s| s == item));
                let system_tag = transcript
                    .trim_start()
                    .get(..8)
                    .is_some_and(|head| head.eq_ignore_ascii_case("<system>"));
                let since = self.user_since.take().unwrap_or(now);
                if !bad_role && !seen_before && !system_tag {
                    remember(&mut self.user_items, item);
                    self.heard(Speaker::User, transcript, since, false, item, now);
                }
            }
            "conversation.item.input_audio_transcription.updated" => {
                self.event(Event::Hearing(text("transcript").to_owned()));
            }
            "error" => self.event(Event::Error(error_text(event, self.engine.vendor()))),
            "input_audio_buffer.speech_started" => self.user_started(now),
            "input_audio_buffer.speech_stopped" => {
                self.turns.user_stopped(now);
                self.event(Event::UserSpeaking(false));
            }
            "response.audio.delta" | "response.output_audio.delta" => self.sound(&message, now),
            "response.audio_transcript.delta" | "response.output_audio_transcript.delta" => {
                let (delta, item) = (text("delta"), text("item_id"));
                self.turns.said(delta);
                if !item.is_empty() {
                    remember(&mut self.assistant_items, item);
                    self.spoken(item).text.push_str(delta);
                }
                let relayed = self.turns.is_relayed(text("response_id"));
                self.heard(Speaker::Voice, delta, now, relayed, item, now);
            }
            "response.created" => {
                let id = event["response"]["id"].as_str().unwrap_or_default();
                self.turns.created(id);
            }
            "response.function_call_arguments.done" => {
                if let Some(call) = self.calls.arguments(event, text("response_id")) {
                    self.tool(&call, now);
                }
            }
            "response.output_item.done" => {
                if let Some(call) = self.calls.item(&event["item"], "") {
                    self.tool(&call, now);
                }
            }
            "response.done" => {
                for call in self.calls.response(&event["response"]) {
                    self.tool(&call, now);
                }
                let id = event["response"]["id"].as_str().unwrap_or_default();
                self.turns.done(id, now);
            }
            _ => {}
        }
        self.run_turns(now);
    }

    fn closed(&mut self, code: u16, reason: &str, now: Ms) {
        let limited = self.engine == Engine::ElevenLabs && now - self.started >= LIMIT_MS;
        self.end(if !self.ready {
            let why = squash(reason);
            End::Refused(if why.is_empty() {
                format!("{} closed the call during setup.", self.engine.vendor())
            } else {
                why
            })
        } else if limited {
            End::SessionLimit
        } else if code == 1000 {
            End::Closed
        } else {
            End::ConnectionLost
        });
    }

    fn tick(&mut self, now: Ms) {
        if self.over {
            return;
        }
        if self.connect_by.is_some_and(|at| now >= at) {
            let vendor = self.engine.vendor();
            self.end(End::Refused(format!(
                "{vendor} did not answer the call in time."
            )));
            return;
        }
        if self.unsilence_at.is_some_and(|at| now >= at) {
            self.unsilence();
        }
        self.report_speaking(now);
        self.turns.tick(now);
        self.run_turns(now);
        if self.engine == Engine::ElevenLabs && self.open && now - self.last_sent >= KEEP_ALIVE_MS {
            self.send(
                json!({"type": "input_audio_buffer.append", "audio": ""}),
                now,
            );
        }
    }

    fn talk_over(&mut self, now: Ms) {
        if self.playback.silence(now) {
            self.unsilence_at = Some(now + CONFIRM_MS);
            self.out.push(Out::Hush(true));
        }
    }

    /// The server hears speech by itself.
    fn user_voice(&mut self, _: Ms) {}

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    fn takes_audio(&self) -> bool {
        self.open && !self.muted && !self.over
    }

    fn speak(&mut self, text: &str, now: Ms) {
        for chunk in chunks(text) {
            self.turns.speak(&chunk, true, now);
        }
        self.run_turns(now);
    }

    fn think(&mut self, note: &str, now: Ms) {
        let note = squash(note);
        if self.ready && !note.is_empty() {
            self.note(&format!("[Task status] {note}"), now);
        }
    }

    fn progress(&mut self, note: Option<&str>, now: Ms) {
        let ask = format!("[System] {}", squash(&progress_instruction(note)));
        self.turns.request(Kind::Progress, Some(ask), now);
        self.run_turns(now);
    }

    fn wrap_up(&mut self, answer: &str, more_items: usize, now: Ms) {
        let ask = format!(
            "[System] {}",
            squash(&wrap_up_instruction(answer, more_items))
        );
        self.turns.request(Kind::Close, Some(ask), now);
        self.run_turns(now);
    }

    fn drop_reply(&mut self, _: Ms) {
        self.turns.drop_relayed();
    }

    fn take(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }
}

#[cfg(test)]
#[path = "realtime_tests.rs"]
mod tests;
