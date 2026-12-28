//! Live voice engines: a provider's voice model holds the conversation and hands real work to
//! Hermes. Ports Desktop `lib/voice-live*.ts`, `lib/realtime-socket-*.ts` and `lib/gemini-live.ts`.
//!
//! The gateway keeps the provider's key and hands out a short-lived token ([`session`]). Wings then
//! talks to the provider directly ([`socket`]). [`realtime`] and [`gemini`] are the two message
//! formats, and [`call`] decides what is said and what becomes work for Hermes. Apart from the
//! first two, nothing here opens a socket or reads a clock: the caller passes the time.

pub mod call;
pub mod captions;
pub mod cards;
mod floor;
pub mod gemini;
mod leaks;
pub mod line;
pub mod progress;
pub mod realtime;
mod reply;
#[cfg(test)]
mod safety_tests;
pub mod session;
pub mod socket;
mod sound;
mod tools;
mod turns;
pub mod wire;
mod words;

use serde_json::Value;

/// Milliseconds on the call's own clock.
pub type Ms = u64;

/// Longest text one instruction to a voice model may carry.
const APPEND_CHARS: usize = 1_400;
const WINDOW_MS: Ms = 5 * 60_000;
const WINDOW_CHARS: usize = 6_000;
const KEPT_FRAGMENTS: usize = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speaker {
    User,
    Voice,
}

/// A piece of transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fragment {
    pub id: u64,
    pub speaker: Speaker,
    pub text: String,
    pub start: Ms,
    pub end: Ms,
    /// The provider's item the words belong to.
    pub item: Option<String>,
    /// The voice is reading out what Hermes wrote, which the chat shows already.
    pub relayed: bool,
}

/// What the voice model asks of Hermes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Ask,
    Steer,
    Cancel,
}

/// What happened in the call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Said(Fragment),
    /// The user cut the voice off: only `heard` of the item's words were played.
    Cut {
        item: String,
        heard: String,
    },
    /// The provider's running guess of what is being said. For display only.
    Hearing(String),
    UserSpeaking(bool),
    Speaking(bool),
    Handoff {
        action: Action,
        request: Option<String>,
        /// All words the user said so far are known.
        settled: bool,
    },
    Error(String),
    /// The provider connection dropped and is reconnecting; pending spoken answers are dropped.
    Reconnected,
}

/// Why a call is over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Closed,
    ConnectionLost,
    SessionLimit,
    /// It never got through, or the provider said why in its own words.
    Refused(String),
}

/// Work for whoever owns the socket and the loudspeakers.
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    Send(Value),
    /// Samples at 24 kHz that follow what is already playing.
    Sound(Vec<i16>),
    StopSound,
    /// Mutes the voice in place, or lets it be heard again.
    Hush(bool),
    /// Ask the gateway for another token and connect with it, dropping the present socket.
    Reconnect(session::Mint),
    Event(Event),
    Ended(End),
}

/// One provider's side of a call. Every method that takes the time may leave work in
/// [`Mouth::take`].
pub trait Mouth: Send {
    /// A token arrived; the socket is being opened with it.
    fn granted(&mut self, grant: &session::Grant, now: Ms);
    /// No token, or the socket could not be opened.
    fn refused(&mut self, why: String, now: Ms);
    fn opened(&mut self, now: Ms);
    fn message(&mut self, message: wire::Incoming, now: Ms);
    fn closed(&mut self, code: u16, reason: &str, now: Ms);
    fn tick(&mut self, now: Ms);
    /// The microphone hears the user over the voice.
    fn talk_over(&mut self, now: Ms);
    /// The microphone hears someone speak.
    fn user_voice(&mut self, now: Ms);
    fn set_muted(&mut self, muted: bool);
    /// Whether microphone sound may be sent now.
    fn takes_audio(&self) -> bool;
    /// Hermes' words, to be said as they are.
    fn speak(&mut self, text: &str, now: Ms);
    /// Something to know, not to say.
    fn think(&mut self, note: &str, now: Ms);
    /// One short line about how the work is going.
    fn progress(&mut self, note: Option<&str>, now: Ms);
    /// Ends an answer of which only the start was read out.
    fn wrap_up(&mut self, answer: &str, more_items: usize, now: Ms);
    /// The request was replaced: nothing of its reply that still waits is said.
    fn drop_reply(&mut self, now: Ms);
    fn take(&mut self) -> Vec<Out>;
}

/// The words of a call.
#[derive(Debug, Default)]
struct Transcript {
    fragments: Vec<Fragment>,
    next: u64,
}

impl Transcript {
    fn push(&mut self, mut fragment: Fragment) -> Fragment {
        self.next += 1;
        fragment.id = self.next;
        self.fragments.push(fragment.clone());
        if self.fragments.len() > KEPT_FRAGMENTS {
            self.fragments.drain(..KEPT_FRAGMENTS / 4);
        }
        fragment
    }

    fn window(&self) -> Vec<Fragment> {
        let Some(last) = self.fragments.last() else {
            return Vec::new();
        };
        let from = last.end.saturating_sub(WINDOW_MS);
        let mut chars = 0;
        let mut kept: Vec<Fragment> = self
            .fragments
            .iter()
            .rev()
            .take_while(|f| {
                chars += f.text.chars().count();
                f.end >= from && chars <= WINDOW_CHARS
            })
            .cloned()
            .collect();
        kept.reverse();
        kept
    }
}

/// `text` with every run of white space as one space.
fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip(text: &str, chars: usize) -> &str {
    text.char_indices()
        .nth(chars)
        .map_or(text, |(at, _)| &text[..at])
}

/// Cuts text for the voice into pieces it accepts, at sentence ends where there are any.
fn chunks(text: &str) -> Vec<String> {
    let clean = squash(text);
    let mut out: Vec<String> = Vec::new();
    for sentence in reply::split_sentences(&clean) {
        let mut rest = sentence;
        while !rest.is_empty() {
            let part = clip(rest, APPEND_CHARS);
            rest = &rest[part.len()..];
            match out.last_mut() {
                Some(last) if last.chars().count() + part.chars().count() < APPEND_CHARS => {
                    last.push(' ');
                    last.push_str(part);
                }
                _ => out.push(part.to_owned()),
            }
        }
    }
    out
}

fn progress_instruction(note: Option<&str>) -> String {
    format!(
        "The user's task is still running; it is not finished. Latest status: {} Tell the user in \
         one short first-person sentence what you are doing now, from that status only (such as \
         \"Still on it, checking prices on the last two now.\"). Never say any part is done, added \
         or ready, do not guess the result and do not call a tool.",
        note.unwrap_or("none yet")
    )
}

fn wrap_up_instruction(answer: &str, more_items: usize) -> String {
    let more = if more_items > 0 {
        format!(" ({more_items} more items)")
    } else {
        String::new()
    };
    format!(
        "You have just said the start of Hermes' answer; the whole answer is shown in the chat. In \
         at most two short sentences, without repeating what was said, tell the user what else it \
         covers{more} and that the full answer is in the chat. Keep every number exact. Do not call \
         a tool. Full answer: {}",
        clip(answer, APPEND_CHARS)
    )
}
