use super::*;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;

use async_channel::{Receiver, Sender};
use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::ComposerAction as CA;
use wings_composer::voice_ui::TalkStatus;
use wings_platform::voice_clean::Heard;
use wings_protocol::api::{Command, Event};
use wings_protocol::core::chat::Row;
use wings_protocol::core::{Client, Phase, Tab};
use wings_protocol::stt_stream::SttMode;
use wings_protocol::voice_live::line::{Command as LineCommand, Signal};
use wings_protocol::voice_live::session::{Engine, History};
use wings_protocol::voice_prefs::LiveWords;
use wings_shell::model::{NavDestination, ShellAction};
use wings_sidebar::model::SidebarAction;

use crate::globals::register_globals;
use crate::live_client::direct_conn;
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

/// A device, a gateway and speakers that only exist in this test.
#[derive(Default)]
pub(crate) struct Fake {
    /// What the gateway says about live voice, and the calls that were made.
    pub(crate) live: Mutex<Option<serde_json::Value>>,
    pub(crate) lines: Mutex<Vec<Line>>,
    no_mic: AtomicBool,
    prefs: Mutex<VoicePrefs>,
    /// Microphones open right now, across every window.
    open: Arc<AtomicUsize>,
    pub(crate) opened: AtomicUsize,
    hold_open: AtomicBool,
    waiting: Mutex<Vec<Sender<Result<Mic, AudioInError>>>>,
    pub(crate) mics: Mutex<Vec<Sender<MicFrame>>>,
    clips: Mutex<Vec<(usize, Sender<WorkerOutcome>)>>,
    spoken: Mutex<Vec<Speech>>,
    streams: Mutex<Vec<Stream>>,
    /// Thinking sounds playing right now.
    thinking: Arc<AtomicUsize>,
}

/// The engine called, what the line was asked for, and the test's end for its signals.
pub(crate) type Line = (Engine, mpsc::Receiver<LineCommand>, Sender<Signal>);

type CallEnds = (mpsc::Sender<LineCommand>, Receiver<Signal>);

/// How words are streamed, and the test's ends for live words and the final text.
type Stream = (SttMode, Sender<String>, Sender<Option<String>>);

struct Speech {
    input: mpsc::Receiver<SpeakInput>,
    cancel: Arc<AtomicBool>,
    heard: Sender<String>,
    done: Sender<Result<(), String>>,
}

impl Speech {
    /// The text handed over since the last look, with a bar where it ends.
    fn text(&self) -> String {
        let piece = |i| match i {
            SpeakInput::Text(text) => text,
            SpeakInput::End => "|".into(),
        };
        self.input.try_iter().map(piece).collect()
    }
}

struct Open(Arc<AtomicUsize>);
impl Drop for Open {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Fake {
    fn mic(&self) -> Mic {
        let (tx, rx) = async_channel::unbounded();
        self.mics.lock().unwrap().push(tx);
        self.open.fetch_add(1, Ordering::SeqCst);
        Mic::new(rx, Open(Arc::clone(&self.open)))
    }
    pub(crate) fn open(&self) -> usize {
        self.open.load(Ordering::SeqCst)
    }
}

impl VoiceIo for Fake {
    fn refusal(&self) -> Option<AudioInError> {
        let none = self.no_mic.load(Ordering::SeqCst);
        none.then_some(AudioInError::Unsupported)
    }
    fn can_speak(&self) -> bool {
        true
    }
    fn open_mic(&self) -> Receiver<Result<Mic, AudioInError>> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = async_channel::bounded(1);
        if self.hold_open.load(Ordering::SeqCst) {
            self.waiting.lock().unwrap().push(tx);
        } else {
            tx.try_send(Ok(self.mic())).unwrap();
        }
        rx
    }
    fn prefs(&self, _: Route) -> Receiver<VoicePrefs> {
        let (tx, rx) = async_channel::bounded(1);
        tx.try_send(self.prefs.lock().unwrap().clone()).unwrap();
        rx
    }
    fn stream(&self, _: Route, mode: SttMode, words: Sender<String>) -> Live {
        let (live, _, _, done) = Live::new();
        self.streams.lock().unwrap().push((mode, words, done));
        live
    }
    fn transcribe(&self, _: Route, pcm: Pcm, _: Arc<AtomicBool>) -> Receiver<WorkerOutcome> {
        let (tx, rx) = async_channel::bounded(1);
        self.clips.lock().unwrap().push((pcm.samples.len(), tx));
        rx
    }
    fn speak(
        &self,
        _: Route,
        input: mpsc::Receiver<SpeakInput>,
        cancel: Arc<AtomicBool>,
        heard: Sender<String>,
    ) -> Receiver<Result<(), String>> {
        let (done, rx) = async_channel::bounded(1);
        self.spoken.lock().unwrap().push(Speech {
            input,
            cancel,
            heard,
            done,
        });
        rx
    }
    fn think(&self) -> Box<dyn std::any::Any> {
        self.thinking.fetch_add(1, Ordering::SeqCst);
        Box::new(Open(Arc::clone(&self.thinking)))
    }
    fn live_status(&self, _: Route) -> Receiver<Result<Option<serde_json::Value>, String>> {
        let (tx, rx) = async_channel::bounded(1);
        tx.try_send(Ok(self.live.lock().unwrap().clone())).unwrap();
        rx
    }
    fn live_prefs(&self, route: Route) -> Receiver<VoicePrefs> {
        self.prefs(route)
    }
    fn call(&self, _: Route, engine: Engine, _: History) -> CallEnds {
        let (commands, inbox) = mpsc::channel();
        let (tx, signals) = async_channel::unbounded();
        self.lines.lock().unwrap().push((engine, inbox, tx));
        (commands, signals)
    }
}

pub(crate) struct Rig {
    pub(crate) io: Arc<Fake>,
    pub(crate) win: WindowHandle<Ws>,
    pub(crate) vcx: VisualTestContext,
    rx: UnboundedReceiver<Command>,
    submitted: Option<u64>,
    said_so: bool,
}

fn window(cx: &mut TestAppContext) -> WindowHandle<Ws> {
    let win = cx.add_window(|_, cx| {
        Ws::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    win.update(cx, |ws, _, _| connect(ws)).unwrap();
    win
}

fn connect(ws: &Ws) {
    let conn = direct_conn("http://127.0.0.1:9".into(), "tok-secret-42".into());
    ws.secondary.upstream().set_connection(Some(conn));
}

impl Rig {
    pub(crate) fn new(cx: &mut TestAppContext) -> Self {
        install_test_guards();
        let (tx, rx) = unbounded_channel();
        let io = Arc::new(Fake::default());
        let shared: Arc<dyn VoiceIo> = Arc::clone(&io) as _;
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            crate::voice_io::set_io(shared, cx);
            let mut client = Client::new(tx);
            client.phase = Phase::Online;
            let tab = |view: u64, id: &str| {
                let mut tab = Tab::new(view);
                (tab.chat.id, tab.chat.stored) = (id.into(), id.into());
                tab
            };
            client.tabs = vec![tab(101, "sess-1"), tab(102, "sess-2")];
            cx.set_global(Pcg(client));
        });
        let win = window(cx);
        let vcx = VisualTestContext::from_window(win.into(), cx);
        Self {
            io,
            win,
            vcx,
            rx,
            submitted: None,
            said_so: false,
        }
    }
    pub(crate) fn ws<R>(&mut self, f: impl FnOnce(&mut Ws, &mut Cx<'_>) -> R) -> R {
        let out = self
            .win
            .update(&mut self.vcx, |ws, _, cx| f(ws, cx))
            .unwrap();
        self.vcx.run_until_parked();
        out
    }
    pub(crate) fn act(&mut self, action: CA) {
        self.ws(|ws, cx| ws.handle_composer_action(action, cx));
    }
    fn talk(&mut self) {
        self.act(CA::Voice(VoiceAction::ToggleTalk));
        assert_eq!(self.status(), Some(TalkStatus::Listening));
    }
    pub(crate) fn status(&mut self) -> Option<TalkStatus> {
        self.ws(|ws, _| ws.workspace.composer.voice.talk.as_ref().map(|t| t.status))
    }
    pub(crate) fn hear(&mut self, level: f32, ms: usize) {
        let mic = self.io.mics.lock().unwrap().last().unwrap().clone();
        let value = (level * 256.0 * 42.0) as i16;
        for _ in 0..ms / 80 {
            let _ = mic.try_send(Ok(Heard::raw(vec![value; 1_280])));
        }
        self.vcx.run_until_parked();
    }
    fn say(&mut self, text: &str) {
        self.hear(0.5, 800);
        self.hear(0.0, 1_440);
        self.transcribed(Ok(text.into()));
    }
    fn transcribed(&mut self, out: Result<String, String>) {
        let clip = self.io.clips.lock().unwrap().pop().expect("a clip");
        assert!(clip.0 > 0);
        clip.1.try_send(WorkerOutcome::Done(out)).unwrap();
        self.vcx.run_until_parked();
    }
    /// Accepts the submitted message, then ends its turn with `text` and syncs.
    pub(crate) fn reply(&mut self, text: &str) {
        self.sent();
        let id = self.submitted.take();
        self.vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                if let Some(id) = id {
                    let result = Ok(serde_json::json!({
                        "admission_id": format!("a-{id}"), "ref": {"session_id": "sess-1"}
                    }));
                    g.0.event(Event::Result { id, result });
                }
                let chat = &mut g.0.tabs[0].chat;
                let i = chat.push("assistant", text.to_owned());
                let row: &mut Row = &mut chat.rows[i];
                (row.streaming, row.completed_at_ms) = (false, Some(1));
                chat.busy = false;
            });
        });
        self.sync();
    }
    fn sync(&mut self) {
        self.ws(|ws, cx| on_sync(ws, cx));
    }
    /// Parameters of every request of one kind since the last look.
    pub(crate) fn answers(&mut self, wanted: &str) -> Vec<serde_json::Value> {
        let all = std::iter::from_fn(|| self.rx.try_recv().ok());
        let answers = all.filter_map(|command| match command {
            Command::Rpc { method, params, .. } if method == wanted => Some(params),
            _ => None,
        });
        answers.collect()
    }
    pub(crate) fn sent(&mut self) -> Vec<String> {
        let mut texts = Vec::new();
        while let Ok(command) = self.rx.try_recv() {
            if let Command::Rpc { id, method, params } = command
                && method == "prompt.submit"
            {
                self.submitted = Some(id);
                self.said_so = params["voice_turn"] == true;
                texts.push(params["text"].as_str().unwrap().to_owned());
            }
        }
        texts
    }
    pub(crate) fn assert_released(&mut self, what: &str) {
        self.vcx.run_until_parked();
        assert_eq!(self.io.open(), 0, "{what} left the microphone open");
        self.ws(|ws, cx| {
            assert!(!ws.voice.is_busy(), "{what}");
            assert!(ws.workspace.composer.voice.talk.is_none(), "{what}");
            assert!(!ws.workspace.composer.voice_active, "{what}");
            assert_eq!(voice_ctrl::active_dictation_count(cx), 0, "{what}");
        });
        assert!(
            self.io
                .spoken
                .lock()
                .unwrap()
                .iter()
                .all(|s| s.cancel.load(Ordering::SeqCst) || s.done.is_closed()),
            "{what} left a reply playing"
        );
    }
}

#[gpui::test]
fn conversation_submits_speaks_and_keeps_the_typed_draft(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.ws(|ws, cx| {
        ws.workspace.composer.text = "half typed".into();
        ws.sync_composer_input(cx);
    });
    r.talk();
    assert_eq!(r.io.open(), 1);
    r.say("how is the build");
    assert_eq!(r.sent(), ["how is the build"]);
    assert!(r.said_so);
    assert_eq!(r.status(), Some(TalkStatus::Thinking));
    r.ws(|ws, _| assert_eq!(ws.workspace.composer.text, "half typed"));
    r.sync();
    r.reply("All green.");
    assert_eq!(r.status(), Some(TalkStatus::Speaking));
    let (heard, done) = {
        let spoken = r.io.spoken.lock().unwrap();
        assert_eq!((spoken.len(), &*spoken[0].text()), (1, "All green.|"));
        (spoken[0].heard.clone(), spoken[0].done.clone())
    };
    heard.try_send(String::new()).unwrap();
    done.try_send(Ok(())).unwrap();
    r.vcx.run_until_parked();
    assert_eq!(r.status(), Some(TalkStatus::Listening));
    // The same microphone serves the whole conversation.
    assert_eq!((r.io.open(), r.io.opened.load(Ordering::SeqCst)), (1, 1));
    r.act(CA::Voice(VoiceAction::EndTalk));
    r.assert_released("End");
}

#[path = "voice_conv_delivery_tests.rs"]
mod delivery;

/// Puts `text` into the running turn's newest reply row, or into a new one.
fn write(r: &mut Rig, text: &str, new_row: bool) {
    r.vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let chat = &mut g.0.tabs[0].chat;
            chat.busy = true;
            if new_row {
                chat.push("assistant", String::new());
            }
            let row = chat.rows.last_mut().unwrap();
            (row.text, row.streaming) = (text.to_owned(), true);
        });
    });
    r.sync();
}

#[gpui::test]
fn a_reply_is_spoken_while_it_streams_across_its_pieces(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    // An older answer must not be read again.
    r.reply("Yesterday it was red.");
    r.talk();
    r.say("how is the build");
    r.sync();
    let said = |r: &Rig| {
        let spoken = r.io.spoken.lock().unwrap();
        spoken.iter().map(Speech::text).collect::<Vec<_>>()
    };
    write(&mut r, "I will", true);
    assert_eq!(r.status(), Some(TalkStatus::Speaking));
    assert_eq!(said(&r), ["I will"]);
    write(&mut r, "I will look.", false);
    assert_eq!(said(&r), [" look."]);
    write(&mut r, "It is", true);
    assert_eq!(said(&r), ["\n\nIt is"]);
    write(&mut r, "It is green.", false);
    r.vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let chat = &mut g.0.tabs[0].chat;
            let row = chat.rows.last_mut().unwrap();
            (row.streaming, row.completed_at_ms) = (false, Some(1));
            chat.busy = false;
        });
    });
    r.sync();
    assert_eq!(said(&r), [" green.|"], "one voice for the whole turn");
}

#[gpui::test]
fn talking_over_the_reply_stops_it(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.talk();
    r.say("how is the build");
    r.sync();
    r.reply("All green, and here is a much longer story about it.");
    let (heard, cancel) = {
        let spoken = r.io.spoken.lock().unwrap();
        (spoken[0].heard.clone(), Arc::clone(&spoken[0].cancel))
    };
    heard.try_send(String::new()).unwrap();
    r.vcx.run_until_parked();
    r.hear(0.0, 640);
    assert!(!cancel.load(Ordering::SeqCst));
    r.hear(0.8, 640);
    assert!(cancel.load(Ordering::SeqCst));
    r.hear(0.0, 1_440);
    r.sent();
    r.transcribed(Ok("what about Windows".into()));
    assert_eq!(r.sent(), ["what about Windows"]);
}

#[gpui::test]
fn every_way_out_releases_the_microphone(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    type Exit = fn(&mut Ws, &mut gpui::Window, &mut Cx<'_>);
    let exits: [(&str, Exit); 8] = [
        ("End", |ws, _, cx| end(ws, cx)),
        ("the Talk shortcut", |ws, _, cx| {
            handle(ws, VoiceAction::ToggleTalk, cx);
        }),
        ("another profile", |ws, _, _| {
            ws.workspace.active_profile = "other".into();
            voice_ctrl::cancel_if_disconnected(ws);
            ws.workspace.active_profile = String::new();
        }),
        ("Settings", |ws, w, cx| {
            ws.navigate_to(NavDestination::Settings, std::time::Instant::now(), w, cx);
            voice_ctrl::cancel_if_disconnected(ws);
            ws.navigate_to(NavDestination::Chats, std::time::Instant::now(), w, cx);
        }),
        ("a new connection", |ws, _, _| {
            ws.live.connection_generation += 1;
            voice_ctrl::cancel_if_disconnected(ws);
        }),
        ("a disconnect", |ws, _, _| {
            ws.connection_mode = ConnectionMode::Disconnected;
            voice_ctrl::cancel_if_disconnected(ws);
            ws.connection_mode = ConnectionMode::Connected;
        }),
        ("the other chat", |ws, w, cx| {
            let other = SidebarAction::SelectSession("sess-2".into());
            ws.handle_sidebar_action(other, w, cx);
        }),
        ("a new chat", |ws, w, cx| ws.start_new_chat(w, cx)),
    ];
    for (what, exit) in exits {
        r.ws(|ws, _| {
            ws.workspace.active_profile = String::new();
            connect(ws);
        });
        r.act(CA::Voice(VoiceAction::ToggleTalk));
        assert_eq!(r.io.open(), 1, "before {what}");
        r.win.update(&mut r.vcx, exit).unwrap();
        r.assert_released(what);
    }
}

#[gpui::test]
fn closing_the_window_or_losing_the_device_releases_it(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    for fault in [MicFault::Slept, MicFault::Device(AudioInError::Denied)] {
        r.talk();
        let mic = r.io.mics.lock().unwrap().last().unwrap().clone();
        mic.try_send(Err(fault)).unwrap();
        r.assert_released("a fault");
    }
    r.act(CA::ToggleVoice);
    assert_eq!(r.io.open(), 1);
    let mic = r.io.mics.lock().unwrap().last().unwrap().clone();
    mic.try_send(Err(MicFault::Slept)).unwrap();
    r.assert_released("sleep while dictating");

    r.talk();
    r.win
        .update(&mut r.vcx, |_, w, _| w.remove_window())
        .unwrap();
    r.vcx.run_until_parked();
    assert_eq!(r.io.open(), 0);
}

#[gpui::test]
fn a_microphone_that_opens_too_late_is_closed(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.io.hold_open.store(true, Ordering::SeqCst);
    for dictation in [false, true] {
        let start = if dictation {
            CA::ToggleVoice
        } else {
            CA::Voice(VoiceAction::ToggleTalk)
        };
        r.act(start.clone());
        r.ws(|ws, _| {
            let talk = ws.workspace.composer.voice.talk.as_ref();
            assert!(talk.is_none_or(|t| !t.mic_open), "no claim to listen yet");
        });
        r.act(start);
        let late = r.io.waiting.lock().unwrap().pop().unwrap();
        let _ = late.try_send(Ok(r.io.mic()));
        drop(late);
        r.assert_released("a late microphone");
    }
}

#[gpui::test]
fn mute_really_closes_the_microphone(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.talk();
    r.act(CA::Voice(VoiceAction::ToggleMute));
    assert_eq!(r.io.open(), 0);
    r.ws(|ws, _| {
        let talk = ws.workspace.composer.voice.talk.clone().unwrap();
        assert!(talk.muted && !talk.mic_open);
        assert!(ws.workspace.composer.voice.levels.is_empty());
    });
    r.act(CA::Voice(VoiceAction::ToggleMute));
    assert_eq!((r.io.open(), r.status()), (1, Some(TalkStatus::Listening)));
}

#[gpui::test]
fn only_one_window_and_one_feature_uses_the_microphone(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    let other = window(cx);
    r.talk();
    // Dictation cannot start inside a conversation.
    r.act(CA::ToggleVoice);
    r.ws(|ws, _| assert!(!ws.workspace.composer.voice_active));
    // Another window taking the microphone ends this conversation.
    other
        .update(&mut r.vcx, |ws, _, cx| {
            ws.handle_composer_action(CA::ToggleVoice, cx);
        })
        .unwrap();
    r.vcx.run_until_parked();
    assert_eq!((r.status(), r.io.open()), (None, 1));
    // And the other way round: its recording is finished, not lost.
    r.talk();
    assert_eq!((r.io.open(), r.io.clips.lock().unwrap().len()), (1, 1));
}

#[gpui::test]
fn dictation_shows_words_and_can_be_canceled_or_sent(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.io.prefs.lock().unwrap().dictation_words = LiveWords::Preview;
    let typed = |r: &mut Rig| r.ws(|ws, _| ws.workspace.composer.text.clone());
    r.act(CA::ToggleVoice);
    r.hear(0.5, 400);
    let words = {
        let streams = r.io.streams.lock().unwrap();
        assert!(streams[0].0.preview && !streams[0].0.conversation);
        streams[0].1.clone()
    };
    words.try_send("hello the".into()).unwrap();
    r.vcx.run_until_parked();
    r.ws(|ws, _| {
        let ui = &ws.workspace.composer.voice;
        assert_eq!((&*ui.words, ui.levels.len()), ("hello the", 5));
    });
    r.act(CA::Voice(VoiceAction::CancelDictation));
    r.assert_released("Cancel");
    assert!(r.io.clips.lock().unwrap().is_empty() && typed(&mut r).is_empty());
    r.ws(|ws, _| assert!(ws.workspace.composer.voice.words.is_empty()));

    r.act(CA::ToggleVoice);
    r.hear(0.5, 400);
    r.act(CA::ToggleVoice);
    assert_eq!(
        r.io.open(),
        0,
        "off closes the microphone before transcribing"
    );
    // A preview's stream has no final text, so the recording is transcribed.
    let done = r.io.streams.lock().unwrap().pop().unwrap().2;
    done.try_send(None).unwrap();
    r.vcx.run_until_parked();
    r.transcribed(Ok("first part".into()));
    assert_eq!((typed(&mut r), r.sent().len()), ("first part".into(), 0));

    r.act(CA::ToggleVoice);
    r.hear(0.5, 400);
    r.act(CA::Voice(VoiceAction::SendDictation));
    let done = r.io.streams.lock().unwrap().pop().unwrap().2;
    done.try_send(Some("and the rest".into())).unwrap();
    r.vcx.run_until_parked();
    assert_eq!(r.sent(), ["first part and the rest"]);
}

#[gpui::test]
fn dictation_stops_at_the_configured_limit(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.io.prefs.lock().unwrap().max_recording_secs = 1;
    r.act(CA::ToggleVoice);
    r.hear(0.5, 960);
    assert_eq!(r.io.open(), 1);
    r.hear(0.5, 160);
    assert_eq!(r.io.open(), 0);
    r.transcribed(Ok("enough".into()));
}

#[gpui::test]
fn talk_during_dictation_keeps_the_words_then_starts(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.act(CA::ToggleVoice);
    r.hear(0.5, 400);
    r.act(CA::Voice(VoiceAction::ToggleTalk));
    assert_eq!((r.status(), r.io.open()), (None, 0));
    r.transcribed(Ok("note to self".into()));
    assert_eq!((r.status(), r.io.open()), (Some(TalkStatus::Listening), 1));
    r.ws(|ws, _| assert_eq!(ws.workspace.composer.text, "note to self"));
}

#[gpui::test]
fn disabled_speech_to_text_and_missing_microphones_are_said(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    let toast = |r: &mut Rig| r.ws(|ws, _| ws.shell.toasts.last().unwrap().title.clone());
    r.io.prefs.lock().unwrap().stt_enabled = false;
    r.act(CA::Voice(VoiceAction::ToggleTalk));
    r.assert_released("speech-to-text off");
    assert_eq!(toast(&mut r), s::NOTIFICATIONS_VOICE_UNAVAILABLE);
    r.io.no_mic.store(true, Ordering::SeqCst);
    let opened = r.io.opened.load(Ordering::SeqCst);
    r.act(CA::Voice(VoiceAction::ToggleTalk));
    r.assert_released("no microphone");
    r.ws(|ws, cx| on_sync(ws, cx));
    r.ws(|ws, _| assert!(ws.workspace.composer.voice.unavailable));
    assert_eq!(r.io.opened.load(Ordering::SeqCst), opened);
}

#[gpui::test]
fn deleting_or_closing_the_chat_ends_its_conversation(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.talk();
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            let id = ws.shell.active_tab().map(|t| t.id.clone());
            ws.handle_shell_action(ShellAction::CloseTab(id.unwrap_or_default()), w, cx);
            ws.apply_live_session_delete("default", "sess-1", cx);
        })
        .unwrap();
    r.assert_released("a deleted chat");
}

#[gpui::test]
fn a_new_chat_keeps_its_conversation_when_it_gets_its_id(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.win
        .update(&mut r.vcx, |ws, w, cx| ws.start_new_chat(w, cx))
        .unwrap();
    r.ws(|ws, _| connect(ws));
    r.talk();
    r.ws(|ws, cx| assert_eq!(turn_snapshot(ws, cx).unwrap().stored, ""));
    r.say("start something new");
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                let c = &mut g.0;
                let chat = &mut c.tabs[c.selected].chat;
                assert!(!["sess-1", "sess-2"].contains(&&*chat.stored));
                (chat.id, chat.stored) = ("sess-9".into(), "sess-9".into());
            });
            ws.sync_live_after(w, cx);
        })
        .unwrap();
    r.vcx.run_until_parked();
    assert_eq!((r.status(), r.io.open()), (Some(TalkStatus::Thinking), 1));
}

#[gpui::test]
fn losing_the_chat_while_hermes_speaks_stops_the_voice(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.talk();
    r.say("how is the build");
    r.sync();
    r.reply("All green.");
    assert_eq!(r.status(), Some(TalkStatus::Speaking));
    r.ws(|ws, _| {
        ws.live.connection_generation += 1;
        voice_ctrl::cancel_if_disconnected(ws);
    });
    r.assert_released("a new connection mid-reply");
}

#[gpui::test]
fn another_chat_in_the_same_tab_ends_the_conversation(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.talk();
    r.vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let tab = &mut g.0.tabs[0];
            (tab.chat.id, tab.chat.stored) = ("sess-7".into(), "sess-7".into());
            tab.binding += 1;
        });
    });
    r.sync();
    r.assert_released("another chat in the tab");
}

#[gpui::test]
fn an_older_microphone_never_replaces_the_current_one(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.io.hold_open.store(true, Ordering::SeqCst);
    r.act(CA::Voice(VoiceAction::ToggleTalk));
    r.act(CA::Voice(VoiceAction::ToggleMute));
    r.act(CA::Voice(VoiceAction::ToggleMute));
    let (current, old) = {
        let mut waiting = r.io.waiting.lock().unwrap();
        assert_eq!(waiting.len(), 2);
        (waiting.pop().unwrap(), waiting.pop().unwrap())
    };
    let _ = old
        .try_send(Ok(r.io.mic()))
        .map(|()| r.vcx.run_until_parked());
    assert_eq!(r.io.open(), 0, "the muted request is stale");
    current.try_send(Ok(r.io.mic())).unwrap();
    r.vcx.run_until_parked();
    assert_eq!((r.io.open(), r.status()), (1, Some(TalkStatus::Listening)));
}

#[gpui::test]
fn talk_and_dictate_have_their_own_shortcuts(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    for (id, talks) in [("composer.voice", true), ("composer.dictate", false)] {
        for on in [true, false] {
            r.win
                .update(&mut r.vcx, |ws, w, cx| {
                    crate::keymap_run::run_menu(ws, id, w, cx);
                })
                .unwrap();
            r.vcx.run_until_parked();
            assert_eq!(r.io.open(), usize::from(on), "{id}");
            assert_eq!(r.status().is_some(), on && talks, "{id}");
        }
    }
}

#[gpui::test]
fn soft_blips_fill_the_silence_while_hermes_works(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    let blips = |r: &Rig| r.io.thinking.load(Ordering::SeqCst);
    let mute_sounds = |r: &mut Rig, mute: bool| {
        r.vcx.update(|_, cx| {
            cx.update_global::<SoundsGlobal, _>(|s, _| {
                s.0.apply(&wings_platform::completion_sound::SoundPrefs {
                    mute_sounds: mute,
                    ..Default::default()
                });
            });
        });
    };
    r.talk();
    assert_eq!(blips(&r), 0);
    r.say("how is the build");
    assert_eq!((r.status(), blips(&r)), (Some(TalkStatus::Thinking), 1));
    // They go on until the reply can be heard, not merely until it starts.
    write(&mut r, "All green.", true);
    assert_eq!((r.status(), blips(&r)), (Some(TalkStatus::Speaking), 1));
    let heard = r.io.spoken.lock().unwrap()[0].heard.clone();
    heard.try_send(String::new()).unwrap();
    r.vcx.run_until_parked();
    assert_eq!(blips(&r), 0);
    r.act(CA::Voice(VoiceAction::EndTalk));

    for (what, muted, wanted) in [("sounds muted", true, true), ("turned off", false, false)] {
        mute_sounds(&mut r, muted);
        r.io.prefs.lock().unwrap().thinking_sound = wanted;
        // The turn before has to end first.
        r.reply("Done.");
        r.talk();
        r.say("and now");
        assert_eq!(
            (r.status(), blips(&r)),
            (Some(TalkStatus::Thinking), 0),
            "{what}"
        );
        r.act(CA::Voice(VoiceAction::EndTalk));
    }
}

#[path = "voice_capture_exit_tests.rs"]
mod capture_exit_tests;
#[path = "voice_reply_tests.rs"]
mod reply_tests;
