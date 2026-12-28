//! Everything voice input touches outside the app: microphone, transcription, settings, speech.
//! Tests replace it, so no test opens a device or a socket.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use async_channel::{Receiver, Sender};
use gpui::{App, Global};
use serde_json::Value;
use wings_platform::audio_in::{
    AudioInError, VOICE_SAMPLE_RATE_HZ, VoiceRecorder, real_audio_in_denied,
};
use wings_platform::audio_out::{self, AudioSink, Pcm};
use wings_platform::thinking_sound::ThinkingSound;
use wings_protocol::api::Connection;
use wings_protocol::stt_stream::{SttInput, SttMode, transcribe_stream, warm_stt};
use wings_protocol::tts::SpeakInput;
use wings_protocol::voice_live::line::{self, Command, Loud, Signal};
use wings_protocol::voice_live::session::{Engine, History, fetch_status};
use wings_protocol::voice_prefs::{LiveWords, VoicePrefs, fetch_voice_prefs};

use crate::speech_glue::voice::speak_now;
use crate::voice_ctrl::{WorkerOutcome, transcribe_pcm};
use crate::voice_mic::Mic;
use crate::workspace::WingsWorkspace;

/// The gateway and agent a voice session belongs to.
#[derive(Clone)]
pub(crate) struct Route {
    pub(crate) conn: Connection,
    pub(crate) profile: Option<String>,
}

impl std::fmt::Debug for Route {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The connection holds the gateway's token.
        f.debug_struct("Route").finish_non_exhaustive()
    }
}

impl Route {
    pub(crate) fn of(ws: &WingsWorkspace) -> Option<Self> {
        Self::for_profile(ws, Some(&ws.workspace.active_profile))
    }

    pub(crate) fn for_profile(ws: &WingsWorkspace, profile: Option<&str>) -> Option<Self> {
        let conn = crate::voice_ctrl::active_conn(ws)?;
        let profile = profile
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned);
        Some(Self { conn, profile })
    }
}

/// One utterance being transcribed while it is spoken. Dropping it hangs up.
pub(crate) struct Live {
    audio: mpsc::Sender<SttInput>,
    cancel: Arc<AtomicBool>,
    done: Receiver<Option<String>>,
}

impl std::fmt::Debug for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Live")
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Live {
    /// Returns the session and the ends its worker reads and answers on.
    pub(crate) fn new() -> (
        Self,
        mpsc::Receiver<SttInput>,
        Arc<AtomicBool>,
        Sender<Option<String>>,
    ) {
        let (audio, input) = mpsc::channel();
        let (tx, done) = async_channel::bounded(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let live = Self {
            audio,
            cancel: Arc::clone(&cancel),
            done,
        };
        (live, input, cancel, tx)
    }

    pub(crate) fn push(&self, pcm: Vec<i16>) {
        let _ = self.audio.send(SttInput::Pcm(pcm));
    }

    /// The final text, or `None` when the recording has to be transcribed instead.
    pub(crate) async fn finish(self) -> Option<String> {
        let _ = self.audio.send(SttInput::End);
        self.done.recv().await.ok().flatten()
    }
}

pub(crate) trait VoiceIo: Send + Sync {
    /// Why this computer cannot record, when that is already known.
    fn refusal(&self) -> Option<AudioInError>;
    /// Whether this computer can play a reply.
    fn can_speak(&self) -> bool;
    fn open_mic(&self) -> Receiver<Result<Mic, AudioInError>>;
    /// Reads the settings and warms the speech-to-text model.
    fn prefs(&self, route: Route) -> Receiver<VoicePrefs>;
    fn stream(&self, route: Route, mode: SttMode, words: Sender<String>) -> Live;
    fn transcribe(
        &self,
        route: Route,
        pcm: Pcm,
        cancel: Arc<AtomicBool>,
    ) -> Receiver<WorkerOutcome>;
    /// Speaks what arrives on `text`, reporting each sentence on `heard` as it is spoken. The
    /// first report may be empty: sound has started.
    fn speak(
        &self,
        route: Route,
        text: mpsc::Receiver<SpeakInput>,
        cancel: Arc<AtomicBool>,
        heard: Sender<String>,
    ) -> Receiver<Result<(), String>>;
    /// Blips softly until the returned handle is dropped.
    fn think(&self) -> Box<dyn std::any::Any>;
    /// Which live engine is chosen and which can start. `None` on a gateway without live voice.
    fn live_status(&self, route: Route) -> Receiver<Result<Option<Value>, String>>;
    /// Reads the settings alone: a live call needs no speech-to-text model.
    fn live_prefs(&self, route: Route) -> Receiver<VoicePrefs>;
    /// Calls a live engine. The line hangs up when told to, or when every sender is gone.
    fn call(
        &self,
        route: Route,
        engine: Engine,
        history: History,
    ) -> (mpsc::Sender<Command>, Receiver<Signal>);
}

/// The loudspeaker of a live call.
struct Speaker(Option<Box<dyn AudioSink>>);

impl Loud for Speaker {
    fn play(&mut self, samples: Vec<i16>) {
        if let Some(sink) = &mut self.0 {
            sink.play(Pcm {
                sample_rate: line::SOUND_RATE,
                samples,
            });
        }
    }

    fn stop(&mut self) {
        if let Some(sink) = &mut self.0 {
            sink.stop();
        }
    }
}

struct Device;

/// Runs `job` on its own thread. A thread that cannot start closes the channel.
fn run<R: Send + 'static>(name: &str, job: impl FnOnce() -> R + Send + 'static) -> Receiver<R> {
    let (tx, rx) = async_channel::bounded(1);
    let _ = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _ = tx.send_blocking(job());
        });
    rx
}

impl VoiceIo for Device {
    fn refusal(&self) -> Option<AudioInError> {
        if real_audio_in_denied() {
            return Some(AudioInError::Denied);
        }
        (!VoiceRecorder::is_supported()).then_some(AudioInError::Unsupported)
    }

    fn can_speak(&self) -> bool {
        audio_out::available()
    }

    fn open_mic(&self) -> Receiver<Result<Mic, AudioInError>> {
        run("wings-voice-open", Mic::open)
    }

    fn prefs(&self, route: Route) -> Receiver<VoicePrefs> {
        let warm = route.clone();
        let _ = run("wings-stt-warm", move || {
            warm_stt(&warm.conn, warm.profile.as_deref())
        });
        run("wings-voice-prefs", move || {
            fetch_voice_prefs(&route.conn, route.profile.as_deref())
        })
    }

    fn stream(&self, route: Route, mode: SttMode, words: Sender<String>) -> Live {
        let (live, input, cancel, done) = Live::new();
        let _ = std::thread::Builder::new()
            .name("wings-voice-words".into())
            .spawn(move || {
                let out = transcribe_stream(
                    &route.conn,
                    route.profile.as_deref(),
                    mode,
                    VOICE_SAMPLE_RATE_HZ,
                    &input,
                    &cancel,
                    |text| {
                        let _ = words.send_blocking(text);
                    },
                );
                let _ = done.send_blocking(out.ok().flatten());
            });
        live
    }

    fn transcribe(
        &self,
        route: Route,
        pcm: Pcm,
        cancel: Arc<AtomicBool>,
    ) -> Receiver<WorkerOutcome> {
        run("wings-voice-transcribe", move || {
            transcribe_pcm(&pcm, &route.conn, route.profile.as_deref(), &cancel)
        })
    }

    fn speak(
        &self,
        route: Route,
        text: mpsc::Receiver<SpeakInput>,
        cancel: Arc<AtomicBool>,
        heard: Sender<String>,
    ) -> Receiver<Result<(), String>> {
        run("wings-voice-speak", move || {
            let profile = route.profile.as_deref();
            speak_now(
                &route.conn,
                profile,
                &mut || match text.try_recv() {
                    Ok(next) => Some(next),
                    Err(mpsc::TryRecvError::Empty) => None,
                    // The conversation is over; `cancel` says so too.
                    Err(mpsc::TryRecvError::Disconnected) => Some(SpeakInput::End),
                },
                &cancel,
                &mut |sentence| {
                    let _ = heard.try_send(sentence);
                },
            )
        })
    }

    fn think(&self) -> Box<dyn std::any::Any> {
        Box::new(ThinkingSound::start())
    }

    fn live_status(&self, route: Route) -> Receiver<Result<Option<Value>, String>> {
        run("wings-voice-status", move || {
            fetch_status(&route.conn, route.profile.as_deref()).map_err(|e| e.to_string())
        })
    }

    fn live_prefs(&self, route: Route) -> Receiver<VoicePrefs> {
        run("wings-voice-prefs", move || {
            fetch_voice_prefs(&route.conn, route.profile.as_deref())
        })
    }

    fn call(
        &self,
        route: Route,
        engine: Engine,
        history: History,
    ) -> (mpsc::Sender<Command>, Receiver<Signal>) {
        let (commands, inbox) = mpsc::channel();
        let (tell, signals) = async_channel::unbounded();
        let dial = Arc::new(line::Gateway {
            conn: route.conn,
            profile: route.profile,
            engine,
        });
        // A thread that cannot start closes the channel; the call then never connects.
        let _ = std::thread::Builder::new()
            .name("wings-voice-line".into())
            .spawn(move || {
                let loud = Box::new(Speaker(audio_out::platform_sink()));
                line::run(engine, history, dial, loud, &inbox, |signal| {
                    let _ = tell.try_send(signal);
                });
            });
        (commands, signals)
    }
}

struct Shared(Arc<dyn VoiceIo>);

impl Global for Shared {}

pub(crate) fn io(cx: &App) -> Arc<dyn VoiceIo> {
    cx.try_global::<Shared>().map_or_else(
        || Arc::new(Device) as Arc<dyn VoiceIo>,
        |s| Arc::clone(&s.0),
    )
}

#[cfg(test)]
pub(crate) fn set_io(io: Arc<dyn VoiceIo>, cx: &mut App) {
    cx.set_global(Shared(io));
}

/// How to stream words for these settings, or `None` when the gateway cannot.
pub(crate) fn stream_mode(words: LiveWords, conversation: bool) -> Option<SttMode> {
    let preview = match words {
        LiveWords::Off => return None,
        LiveWords::Stream => false,
        LiveWords::Preview => true,
    };
    Some(SttMode {
        conversation,
        preview,
    })
}
