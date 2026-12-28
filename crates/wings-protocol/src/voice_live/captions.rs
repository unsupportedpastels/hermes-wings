//! What a call adds to the chat: the voice's own words and what the user said to it. Requests and
//! what the voice reads for Hermes are in the chat already. Desktop `hooks/live-voice-captions.ts`.

use super::{Fragment, Ms, Speaker, squash};

/// Time for a hand-off to follow the voice's "On it.".
const REPLY_GRACE_MS: Ms = 1_500;
const UNANSWERED_MS: Ms = 15_000;
const VOICE_SETTLE_MS: Ms = 1_200;
const USER_SETTLE_MS: Ms = 1_600;
const INTERJECTION_WORDS: usize = 3;
/// A longer pause after a reading ends it: what follows is the voice's own.
const RELAY_GAP_MS: Ms = 500;
const ENDS: &[char] = &['.', '!', '?', '\u{3002}', '\u{ff01}', '\u{ff1f}'];
const CLOSERS: &[char] = &['"', '\'', '\u{201d}', '\u{2019}', ')', ']'];

/// One line for the chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub speaker: Speaker,
    pub text: String,
    /// The chat's last row when the line began.
    pub after: Option<u64>,
    /// When it began, on the call's clock.
    pub start: Ms,
}

/// The lines of one chat's calls. They are kept in memory only.
#[derive(Clone, Debug, Default)]
pub struct Kept {
    chat: String,
    /// Each with the time it began, in milliseconds since 1970.
    lines: Vec<(i64, Line)>,
}

impl Kept {
    /// Adds a line to the chat with stored id `chat`. A new chat gets its id with its first message.
    pub fn add(&mut self, chat: &str, at_ms: i64, line: Line) {
        if !self.chat.is_empty() && self.chat != chat {
            self.lines.clear();
        }
        chat.clone_into(&mut self.chat);
        self.lines.push((at_ms, line));
    }

    pub fn of(&self, chat: &str) -> &[(i64, Line)] {
        if self.chat.is_empty() || self.chat == chat {
            &self.lines
        } else {
            &[]
        }
    }
}

#[derive(Clone, Debug)]
struct Open {
    speaker: Speaker,
    text: String,
    after: Option<u64>,
    key: Option<String>,
    /// The user's utterance that was open when this voice line began.
    over: Option<String>,
    backchannel: bool,
    relayed: bool,
    start: Ms,
    end: Ms,
    last: u64,
}

impl Open {
    fn new(f: &Fragment, key: Option<String>, after: Option<u64>) -> Self {
        Self {
            speaker: f.speaker,
            text: String::new(),
            after,
            key,
            over: None,
            backchannel: false,
            relayed: f.relayed,
            start: f.start,
            end: f.end,
            last: f.id,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Captions {
    /// The chat's last row now.
    pub after: Option<u64>,
    user: Option<Open>,
    voice: Option<Open>,
    user_until: Ms,
    voice_until: Ms,
    release_at: Option<Ms>,
    queue: Vec<Open>,
    utterances: u64,
    hearing: String,
    lines: Vec<Line>,
    /// The user's words shown as small talk, by their last fragment.
    filed: Vec<u64>,
}

fn has_words(text: &str) -> bool {
    text.contains(char::is_alphanumeric)
}

fn ends_sentence(text: &str) -> bool {
    text.trim_end().trim_end_matches(CLOSERS).ends_with(ENDS)
}

fn is_interjection(text: &str) -> bool {
    ends_sentence(text) && text.split_whitespace().count() <= INTERJECTION_WORDS
}

/// Where the first sentence of `text` ends.
fn sentence_end(text: &str) -> Option<usize> {
    let end = text.find(ENDS)?;
    let rest = &text[end..];
    let close = rest.trim_start_matches(ENDS).trim_start_matches(CLOSERS);
    let at = text.len() - close.len();
    (close.is_empty() || close.starts_with(char::is_whitespace)).then_some(at)
}

impl Captions {
    pub fn take_lines(&mut self) -> Vec<Line> {
        std::mem::take(&mut self.lines)
    }

    pub fn take_filed(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.filed)
    }

    /// What the user said that is not in the chat yet.
    pub fn interim(&self) -> String {
        let waiting = self.queue.iter().filter(|l| l.speaker == Speaker::User);
        let open = waiting.chain(&self.user).map(|l| l.text.as_str());
        let all: Vec<&str> = open.chain([self.hearing.as_str()]).collect();
        squash(&all.join(" "))
    }

    pub fn hearing(&mut self, text: String) {
        self.hearing = text;
    }

    pub fn said(&mut self, f: &Fragment, now: Ms) {
        match f.speaker {
            Speaker::User if !f.text.trim().is_empty() => self.user_said(f, now),
            Speaker::Voice if !f.text.is_empty() => self.voice_said(f, now),
            _ => {}
        }
    }

    fn user_said(&mut self, f: &Fragment, now: Ms) {
        let open = self.user.as_ref().and_then(|l| l.key.clone());
        let key = f.item.clone().or(open).unwrap_or_else(|| {
            self.utterances += 1;
            format!("utterance {}", self.utterances)
        });
        if self
            .user
            .as_ref()
            .is_some_and(|l| l.key.as_ref() != Some(&key))
        {
            self.close_user(now);
        }
        if has_words(&f.text) {
            // The user went on over what the voice began to say meanwhile.
            let inside = |l: &Open| l.over.as_ref() == Some(&key) && f.start > l.start;
            if self
                .voice
                .as_ref()
                .is_some_and(|l| inside(l) && !l.relayed && is_interjection(&l.text))
            {
                self.voice = None;
            }
            let said = self.voice.iter_mut().chain(&mut self.queue);
            for line in said.filter(|l| l.speaker == Speaker::Voice && inside(l)) {
                line.backchannel = true;
            }
        }
        let after = self.after;
        let line = self
            .user
            .get_or_insert_with(|| Open::new(f, Some(key), after));
        line.text.push_str(&f.text);
        (line.end, line.last) = (f.end, f.id);
        self.hearing.clear();
        self.user_until = now + USER_SETTLE_MS;
        self.release_at = None;
    }

    fn voice_said(&mut self, f: &Fragment, now: Ms) {
        let mut text = f.text.as_str();
        if let Some(line) = &self.voice {
            let other = line.key.is_some() && f.item.is_some() && line.key != f.item;
            let read = line.relayed && !f.relayed && f.start > line.end + RELAY_GAP_MS;
            if other || read {
                self.close_voice(now);
            }
        }
        // Handed something to read, the voice finishes its own sentence first.
        if let Some(line) = self.voice.as_mut().filter(|l| f.relayed && !l.relayed) {
            let end = if ends_sentence(&line.text) {
                Some(0)
            } else {
                sentence_end(text)
            };
            line.text.push_str(&text[..end.unwrap_or(text.len())]);
            self.voice_until = now + VOICE_SETTLE_MS;
            let Some(end) = end else {
                return;
            };
            text = &text[end..];
            self.close_voice(now);
        }
        let over = self.user.as_ref().and_then(|l| l.key.clone());
        let after = self.after;
        let line = self.voice.get_or_insert_with(|| Open {
            over,
            ..Open::new(f, f.item.clone(), after)
        });
        line.text.push_str(text);
        (line.end, line.last) = (f.end, f.id);
        self.voice_until = now + VOICE_SETTLE_MS;
    }

    /// Of an interrupted reply only what was heard stays.
    pub fn cut(&mut self, item: &str, heard: &str) {
        for line in self.voice.iter_mut().chain(&mut self.queue) {
            if line.speaker == Speaker::Voice && line.key.as_deref() == Some(item) {
                heard.clone_into(&mut line.text);
            }
        }
    }

    /// Hermes took what the user just said, which gives it a message of its own.
    pub fn delegated(&mut self, now: Ms, speaking: bool) {
        self.user = None;
        self.hearing.clear();
        self.queue.retain(|l| l.speaker == Speaker::Voice);
        self.release(now, speaking);
    }

    pub fn tick(&mut self, now: Ms, speaking: bool) {
        if self.voice.is_some() && now >= self.voice_until {
            if speaking {
                self.voice_until = now + VOICE_SETTLE_MS;
            } else {
                self.close_voice(now);
            }
        }
        if self.user.is_some() && now >= self.user_until {
            self.close_user(now);
        }
        if self.release_at.is_some_and(|at| now >= at) {
            self.release(now, speaking);
        }
    }

    /// The call is over.
    pub fn flush(&mut self, now: Ms) {
        self.close_voice(now);
        self.close_user(now);
        self.release(now, false);
        self.hearing.clear();
    }

    fn close_voice(&mut self, now: Ms) {
        if let Some(line) = self.voice.take() {
            self.queue.push(line);
            self.settle(now);
        }
    }

    fn close_user(&mut self, now: Ms) {
        if let Some(line) = self.user.take() {
            self.queue.push(line);
            self.settle(now);
        }
    }

    /// The user's words wait for the voice's reply, or for a hand-off.
    fn settle(&mut self, now: Ms) {
        if self.user.is_some() {
            return;
        }
        let user = self.queue.iter().filter(|l| l.speaker == Speaker::User);
        let first = user.map(|l| l.start).min();
        let replied = |l: &Open| l.speaker == Speaker::Voice && first.is_some_and(|f| f <= l.start);
        let wait = match first {
            None => 0,
            Some(_) if self.queue.iter().any(replied) => REPLY_GRACE_MS,
            Some(_) => UNANSWERED_MS,
        };
        self.release_at = Some(now + wait);
    }

    /// Puts into the chat what was said before a voice line that is still open.
    fn release(&mut self, now: Ms, speaking: bool) {
        if self.user.is_some() {
            return;
        }
        if speaking {
            self.release_at = Some(now + VOICE_SETTLE_MS);
            return;
        }
        self.release_at = None;
        let open = self.voice.as_ref().map_or(Ms::MAX, |l| l.start);
        self.queue.sort_by_key(|l| l.start);
        let count = self.queue.partition_point(|l| l.start < open);
        for line in self.queue.drain(..count) {
            let text = squash(&line.text);
            if line.relayed || line.backchannel || !has_words(&text) {
                continue;
            }
            if line.speaker == Speaker::User {
                self.filed.push(line.last);
            }
            self.lines.push(Line {
                speaker: line.speaker,
                text,
                after: line.after,
                start: line.start,
            });
        }
    }
}

#[cfg(test)]
#[path = "captions_tests.rs"]
mod tests;
