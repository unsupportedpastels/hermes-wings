//! Read the actual conversation output between pump wakes, before completion can mask delay.
use super::*;
use crate::{
    voice_conv::tests::Fake,
    voice_ctrl::WorkerOutcome,
    voice_io::{Live, Route, VoiceIo, set_io},
    voice_mic::Mic,
};
use async_channel::{Receiver, Sender};
use std::sync::{Arc, Mutex, atomic::AtomicBool};
use wings_composer::voice_ui::VoiceAction;
use wings_platform::{audio_in::AudioInError, audio_out::Pcm, voice_clean::Heard};
use wings_protocol::{
    stt_stream::SttMode,
    tts::SpeakInput,
    voice_live::{
        line,
        session::{Engine, History},
    },
    voice_prefs::VoicePrefs,
};

#[derive(Default)]
struct Recorder {
    fake: Fake,
    words: Mutex<Option<mpsc::Receiver<SpeakInput>>>,
    done: Mutex<Option<Sender<Result<(), String>>>>,
}
impl Recorder {
    fn take(&self) -> String {
        self.words
            .lock()
            .unwrap()
            .as_ref()
            .expect("playback")
            .try_iter()
            .map(|piece| match piece {
                SpeakInput::Text(t) => t,
                SpeakInput::End => "|".into(),
            })
            .collect()
    }
}
impl VoiceIo for Recorder {
    fn refusal(&self) -> Option<AudioInError> {
        None
    }
    fn can_speak(&self) -> bool {
        true
    }
    fn open_mic(&self) -> Receiver<Result<Mic, AudioInError>> {
        self.fake.open_mic()
    }
    fn prefs(&self, r: Route) -> Receiver<VoicePrefs> {
        self.fake.prefs(r)
    }
    fn stream(&self, r: Route, m: SttMode, w: Sender<String>) -> Live {
        self.fake.stream(r, m, w)
    }
    fn transcribe(&self, _: Route, _: Pcm, _: Arc<AtomicBool>) -> Receiver<WorkerOutcome> {
        let (tx, rx) = async_channel::bounded(1);
        tx.try_send(WorkerOutcome::Done(Ok("check build".into())))
            .unwrap();
        rx
    }
    fn speak(
        &self,
        _: Route,
        input: mpsc::Receiver<SpeakInput>,
        _: Arc<AtomicBool>,
        _: Sender<String>,
    ) -> Receiver<Result<(), String>> {
        let (tx, rx) = async_channel::bounded(1);
        assert!(self.words.lock().unwrap().replace(input).is_none());
        *self.done.lock().unwrap() = Some(tx);
        rx
    }
    fn think(&self) -> Box<dyn std::any::Any> {
        self.fake.think()
    }
    fn live_status(&self, r: Route) -> Receiver<Result<Option<serde_json::Value>, String>> {
        self.fake.live_status(r)
    }
    fn live_prefs(&self, r: Route) -> Receiver<VoicePrefs> {
        self.fake.live_prefs(r)
    }
    fn call(
        &self,
        r: Route,
        e: Engine,
        h: History,
    ) -> (mpsc::Sender<line::Command>, Receiver<line::Signal>) {
        self.fake.call(r, e, h)
    }
}

#[gpui::test]
fn hidden_conversation_gets_each_phrase_before_the_turn_ends(cx: &mut TestAppContext) {
    let mut p = Pump::new(cx);
    let io = Arc::new(Recorder::default());
    p.a.update(cx, |ws, _, cx| {
        set_io(io.clone(), cx);
        ws.secondary
            .upstream()
            .set_connection(Some(crate::live_client::direct_conn(
                "http://127.0.0.1:9".into(),
                String::new(),
            )));
        crate::voice_conv::handle(ws, VoiceAction::ToggleTalk, cx);
    })
    .unwrap();
    cx.run_until_parked();
    let frames = io.fake.mics.lock().unwrap()[0].clone();
    for (n, sample) in [(10, 5376), (18, 0)] {
        for _ in 0..n {
            frames.try_send(Ok(Heard::raw(vec![sample; 1280]))).unwrap();
        }
        cx.run_until_parked();
    }
    let sent: Vec<_> = std::iter::from_fn(|| p.wire.try_recv().ok())
        .filter_map(|c| match c {
            Command::Rpc { id, method, params } if method == "prompt.submit" => {
                Some((id, params["text"].clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, "check build");
    cx.simulate_window_visibility_change(p.a.into(), Hidden);
    p.send(
        cx,
        [
            Event::Result {
                id: sent[0].0,
                result: Ok(json!({"admission_id":"sent","ref":{"session_id":"a"}})),
            },
            event("a", "message.start", json!({})),
        ],
    );
    p.send(cx, [delta("a", "It is")]);
    tick(cx, 16);
    assert_eq!(io.take(), "It is");
    let a = work(p.a, cx);
    p.send(cx, [delta("a", " green")]);
    tick(cx, 24);
    assert_eq!(io.take(), " green");
    p.send(
        cx,
        [
            event("a", "subagent.progress", json!({"subagent_id":"worker"})),
            delta("a", " today"),
        ],
    );
    tick(cx, 40);
    assert_eq!(io.take(), " today");
    assert_eq!(
        since(p.a, cx, a)[4],
        0,
        "voice should not force a hidden projection"
    );
    p.send(
        cx,
        [event(
            "a",
            "message.complete",
            json!({"text":"It is green today."}),
        )],
    );
    assert_eq!(io.take(), ".|");
    p.a.update(cx, |ws, _, cx| crate::voice_conv::end(ws, cx))
        .unwrap();
}
