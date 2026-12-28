//! The open line of a call: one thread that owns the provider's socket and the loudspeaker, so a busy
//! window never makes the voice stutter. The line hangs up when its [`Command`] sender is dropped,
//! whatever the reason.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, TrySendError, channel};
use std::time::{Duration, Instant};

use super::gemini::Gemini;
use super::realtime::Realtime;
use super::session::{Engine, Fallback, Grant, History, Mint, mint};
use super::sound::PER_MS;
use super::{End, Event, Mouth, Ms, Out, socket, wire};
use crate::api::Connection;
use crate::ws_tunnel::{UpstreamWsStream, WsMessage};

/// Rate of the voice's sound.
pub const SOUND_RATE: u32 = 24_000;
const POLL: Duration = Duration::from_millis(10);
/// Samples in one message: a tenth of a second at 16 kHz, and what Desktop sends to Gemini.
const PIECE: usize = 1_600;
const GEMINI_PIECE: usize = 1_024;
/// Sound that a slow connection cannot take is left out rather than sent late.
const WAITING: usize = 32;

/// What the window asks of the line.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Sound from the microphone, without the voice's echo.
    Mic {
        pcm: Vec<i16>,
        /// Someone speaks.
        voice: bool,
        /// Someone speaks over the voice.
        over: bool,
    },
    Mute(bool),
    Speak(String),
    Think(String),
    Progress(Option<String>),
    WrapUp {
        answer: String,
        more_items: usize,
    },
    DropReply,
    HangUp,
}

/// What the window hears from the line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    /// The provider answered. `fallback`: on another account than the first choice.
    Connected {
        fallback: Option<Fallback>,
    },
    Event(Event),
    /// The line is closed. Always the last signal.
    Ended {
        end: End,
        seconds: u64,
    },
}

/// The loudspeaker.
pub trait Loud {
    /// Plays samples at [`SOUND_RATE`] after what is playing already.
    fn play(&mut self, samples: Vec<i16>);
    fn stop(&mut self);
}

/// How the line gets its token and its socket.
pub trait Dial: Send + Sync {
    fn mint(&self, wanted: &Mint) -> Result<Grant, String>;
    fn open(&self, grant: &Grant) -> Result<UpstreamWsStream, String>;
}

/// The gateway for tokens, and the provider's own server.
pub struct Gateway {
    pub conn: Connection,
    pub profile: Option<String>,
    pub engine: Engine,
}

impl Dial for Gateway {
    fn mint(&self, wanted: &Mint) -> Result<Grant, String> {
        mint(&self.conn, self.profile.as_deref(), self.engine, wanted)
    }

    fn open(&self, grant: &Grant) -> Result<UpstreamWsStream, String> {
        socket::open(grant)
    }
}

/// Plays the voice, and can mute it in place: it goes on where it would be by then.
struct Player {
    loud: Box<dyn Loud>,
    /// What has not been heard yet, and when the last of it will have been.
    rest: VecDeque<i16>,
    ends: Ms,
    hushed: bool,
}

impl Player {
    fn trim(&mut self, now: Ms) {
        let left = (self.ends.saturating_sub(now) * PER_MS) as usize;
        let heard = self.rest.len().saturating_sub(left);
        self.rest.drain(..heard);
    }

    fn play(&mut self, samples: Vec<i16>, now: Ms) {
        self.trim(now);
        self.ends = self.ends.max(now) + samples.len() as Ms / PER_MS;
        self.rest.extend(&samples);
        if !self.hushed {
            self.loud.play(samples);
        }
    }

    fn stop(&mut self) {
        self.rest.clear();
        self.ends = 0;
        self.loud.stop();
    }

    fn hush(&mut self, hushed: bool, now: Ms) {
        if hushed == self.hushed {
            return;
        }
        self.hushed = hushed;
        if hushed {
            self.loud.stop();
            return;
        }
        self.trim(now);
        let rest: Vec<i16> = self.rest.iter().copied().collect();
        if !rest.is_empty() {
            self.loud.play(rest);
        }
    }
}

type Dialed = Result<(Grant, UpstreamWsStream), String>;

struct Line {
    engine: Engine,
    dial: Arc<dyn Dial>,
    mouth: Box<dyn Mouth>,
    player: Player,
    socket: Option<UpstreamWsStream>,
    dialing: Option<Receiver<Dialed>>,
    outbox: VecDeque<WsMessage>,
    encoder: wire::Encoder,
    mic: Vec<i16>,
    muted: bool,
    connected: bool,
    secrets: Vec<String>,
}

impl Line {
    fn dial(&mut self, wanted: Mint) {
        self.hang_up();
        let (done, dialed) = channel();
        let dial = Arc::clone(&self.dial);
        // On its own thread, so that hanging up never waits for a slow gateway.
        let job = move || {
            let out = dial.mint(&wanted);
            let out = out.and_then(|grant| match dial.open(&grant) {
                Ok(socket) => Ok((grant, socket)),
                Err(why) => {
                    let secrets = grant.secrets();
                    let refs: Vec<&str> = secrets.iter().map(String::as_str).collect();
                    Err(crate::core::Client::redact_credential_shapes(
                        &crate::core::Client::scrub_literals(&why, &refs, false),
                    ))
                }
            });
            // Nobody waits any more: dropping the socket closes it.
            let _ = done.send(out);
        };
        let thread = std::thread::Builder::new().name("wings-voice-dial".into());
        // A thread that cannot start drops `done`, which reads as a refusal.
        let _ = thread.spawn(job);
        self.dialing = Some(dialed);
    }

    fn hang_up(&mut self) {
        self.outbox.clear();
        self.dialing = None;
        if let Some(socket) = self.socket.take() {
            let bye = WsMessage::Close(Some((1000, "closed".into())));
            let _ = socket.outbound.try_send(bye);
        }
    }

    fn command(&mut self, command: Command, now: Ms) {
        let mouth = &mut self.mouth;
        match command {
            Command::Mic { pcm, voice, over } => {
                if self.muted {
                    return;
                }
                if voice {
                    mouth.user_voice(now);
                }
                if over {
                    mouth.talk_over(now);
                }
                self.mic.extend(pcm);
                self.send_mic();
            }
            Command::Mute(muted) => {
                self.muted = muted;
                self.mic.clear();
                mouth.set_muted(muted);
            }
            Command::Speak(text) => mouth.speak(&text, now),
            Command::Think(note) => mouth.think(&note, now),
            Command::Progress(note) => mouth.progress(note.as_deref(), now),
            Command::WrapUp { answer, more_items } => mouth.wrap_up(&answer, more_items, now),
            Command::DropReply => mouth.drop_reply(now),
            // Ends the loop in `run`.
            Command::HangUp => {}
        }
    }

    fn send_mic(&mut self) {
        let gemini = self.engine == Engine::Gemini;
        if !self.mouth.takes_audio() {
            self.mic.clear();
            return;
        }
        let size = if gemini { GEMINI_PIECE } else { PIECE };
        while self.mic.len() >= size {
            let piece: Vec<i16> = self.mic.drain(..size).collect();
            if self.outbox.len() < WAITING {
                let message = self.encoder.audio(&piece);
                self.outbox.push_back(WsMessage::Text(message));
            }
        }
    }

    fn remember_secrets(&mut self, grant: &Grant) {
        for secret in grant.secrets() {
            if !self.secrets.contains(&secret) {
                if self.secrets.len() >= 16 {
                    self.secrets.remove(0);
                }
                self.secrets.push(secret);
            }
        }
    }

    fn scrub(&self, text: &str) -> String {
        let refs: Vec<&str> = self.secrets.iter().map(String::as_str).collect();
        let clean = crate::core::Client::scrub_literals(text, &refs, false);
        crate::core::Client::redact_credential_shapes(&clean)
    }

    fn dialed(&mut self, now: Ms, tell: &mut dyn FnMut(Signal)) {
        let result = match self.dialing.as_ref().map(Receiver::try_recv) {
            None | Some(Err(TryRecvError::Empty)) => return,
            Some(Err(TryRecvError::Disconnected)) => {
                Err(format!("Could not connect to {}.", self.engine.vendor()))
            }
            Some(Ok(result)) => result,
        };
        self.dialing = None;
        match result {
            Ok((grant, socket)) => {
                self.remember_secrets(&grant);
                self.mouth.granted(&grant, now);
                self.socket = Some(socket);
                self.mouth.opened(now);
                if !std::mem::replace(&mut self.connected, true) {
                    let fallback = grant.fallback;
                    tell(Signal::Connected { fallback });
                }
            }
            Err(why) => {
                let why = self.scrub(&why);
                self.mouth.refused(why, now);
            }
        }
    }

    fn receive(&mut self, now: Ms) {
        while let Some(socket) = &self.socket {
            let (code, reason) = match socket.inbound.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(Ok(WsMessage::Text(text))) => {
                    self.read(text.as_bytes(), now);
                    continue;
                }
                Ok(Ok(WsMessage::Binary(bytes))) => {
                    self.read(&bytes, now);
                    continue;
                }
                Ok(Ok(WsMessage::Ping(_) | WsMessage::Pong(_))) => continue,
                Ok(Ok(WsMessage::Close(why))) => why.unwrap_or((1005, String::new())),
                Ok(Err(_)) | Err(TryRecvError::Disconnected) => (1006, String::new()),
            };
            self.socket = None;
            self.mouth.closed(code, &reason, now);
        }
    }

    fn read(&mut self, bytes: &[u8], now: Ms) {
        if let Some(message) = wire::read(self.engine, bytes) {
            self.mouth.message(message, now);
        }
    }

    /// Carries out what the engine asks for. Returns why the call is over, once it is.
    fn work(&mut self, now: Ms, tell: &mut dyn FnMut(Signal)) -> Option<End> {
        for out in self.mouth.take() {
            match out {
                Out::Send(message) => {
                    self.outbox.push_back(WsMessage::Text(message.to_string()));
                }
                Out::Sound(samples) => self.player.play(samples, now),
                Out::StopSound => self.player.stop(),
                Out::Hush(hushed) => self.player.hush(hushed, now),
                Out::Reconnect(wanted) => self.dial(wanted),
                Out::Event(Event::Error(text)) => {
                    tell(Signal::Event(Event::Error(self.scrub(&text))));
                }
                Out::Event(event) => tell(Signal::Event(event)),
                Out::Ended(End::Refused(why)) => return Some(End::Refused(self.scrub(&why))),
                Out::Ended(end) => return Some(end),
            }
        }
        while let (Some(socket), Some(message)) = (&self.socket, self.outbox.pop_front()) {
            match socket.outbound.try_send(message) {
                Ok(()) => {}
                Err(TrySendError::Full(message)) => {
                    self.outbox.push_front(message);
                    break;
                }
                // The reason follows from the other direction.
                Err(TrySendError::Disconnected(_)) => break,
            }
        }
        None
    }
}

/// Holds a call until it ends or `commands` is dropped. Blocks.
pub fn run(
    engine: Engine,
    history: History,
    dial: Arc<dyn Dial>,
    loud: Box<dyn Loud>,
    commands: &Receiver<Command>,
    mut tell: impl FnMut(Signal),
) {
    let start = Instant::now();
    let clock = || start.elapsed().as_millis() as Ms;
    let mouth: Box<dyn Mouth> = if engine == Engine::Gemini {
        Box::new(Gemini::new(history.clone()))
    } else {
        Box::new(Realtime::new(engine, 0))
    };
    let mut line = Line {
        engine,
        dial,
        mouth,
        player: Player {
            loud,
            rest: VecDeque::new(),
            ends: 0,
            hushed: false,
        },
        socket: None,
        dialing: None,
        outbox: VecDeque::new(),
        encoder: wire::Encoder::new(engine),
        mic: Vec::new(),
        muted: false,
        connected: false,
        secrets: Vec::new(),
    };
    line.dial(Mint {
        history,
        ..Mint::default()
    });
    let end = loop {
        match commands.recv_timeout(POLL) {
            Ok(first) => {
                let more = std::iter::from_fn(|| commands.try_recv().ok());
                let mut all: Vec<Command> = std::iter::once(first).chain(more).collect();
                if all.contains(&Command::HangUp) {
                    break None;
                }
                for command in all.drain(..) {
                    line.command(command, clock());
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break None,
        }
        let now = clock();
        line.dialed(now, &mut tell);
        line.receive(now);
        line.mouth.tick(now);
        if let Some(end) = line.work(now, &mut tell) {
            break Some(end);
        }
    };
    line.player.stop();
    line.hang_up();
    if let Some(end) = end {
        let seconds = start.elapsed().as_secs();
        tell(Signal::Ended { end, seconds });
    }
}

#[cfg(test)]
#[path = "line_tests.rs"]
mod tests;
