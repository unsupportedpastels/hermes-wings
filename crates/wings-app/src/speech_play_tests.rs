use super::*;
use std::sync::{Arc, Mutex};

/// Speakers that only write down what they are given; `None` is a stop.
#[derive(Clone, Default)]
struct Speakers(Arc<Mutex<Vec<Option<Pcm>>>>);

impl AudioSink for Speakers {
    fn play(&mut self, pcm: Pcm) -> bool {
        self.0.lock().unwrap().push(Some(pcm));
        true
    }
    fn stop(&mut self) {
        self.0.lock().unwrap().push(None);
    }
}

impl Speakers {
    fn lengths(&self) -> Vec<Option<usize>> {
        let log = self.0.lock().unwrap();
        log.iter()
            .map(|p| p.as_ref().map(|p| p.samples.len()))
            .collect()
    }
}

const RATE: u32 = 8_000;

fn tone(samples: usize) -> Pcm {
    Pcm {
        sample_rate: RATE,
        samples: vec![7; samples],
    }
}

type StreamFn = dyn Fn(
    &mut dyn FnMut() -> Option<SpeakInput>,
    &mut dyn FnMut(SpeakEvent),
) -> Result<SpeakOutcome, String>;

type ClipFn = dyn Fn(&str, &AtomicBool) -> Clip;

struct Fake {
    stream: Box<StreamFn>,
    clip: Box<ClipFn>,
    asked: Mutex<Vec<String>>,
}

impl Fake {
    fn new(
        stream: impl Fn(
            &mut dyn FnMut() -> Option<SpeakInput>,
            &mut dyn FnMut(SpeakEvent),
        ) -> Result<SpeakOutcome, String>
        + 'static,
        clip: impl Fn(&str, &AtomicBool) -> Clip + 'static,
    ) -> Self {
        Self {
            stream: Box::new(stream),
            clip: Box::new(clip),
            asked: Mutex::default(),
        }
    }
    /// A gateway that cannot stream this voice.
    fn clips(clip: impl Fn(&str, &AtomicBool) -> Clip + 'static) -> Self {
        let refuse = |input: &mut dyn FnMut() -> Option<SpeakInput>,
                      _: &mut dyn FnMut(SpeakEvent)| {
            input();
            Ok(SpeakOutcome::Fallback("no samples".into()))
        };
        Self::new(refuse, clip)
    }
    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

impl Voice for Fake {
    fn stream(
        &self,
        input: &mut dyn FnMut() -> Option<SpeakInput>,
        _: &AtomicBool,
        on_event: &mut dyn FnMut(SpeakEvent),
    ) -> Result<SpeakOutcome, String> {
        (self.stream)(input, on_event)
    }
    fn clip(&self, text: &str, cancel: &AtomicBool) -> Clip {
        self.asked.lock().unwrap().push(text.to_owned());
        (self.clip)(text, cancel)
    }
}

fn whole(text: &str) -> impl FnMut() -> Option<SpeakInput> {
    let mut frames = vec![SpeakInput::End, SpeakInput::Text(text.into())];
    move || frames.pop()
}

fn run(voice: &Fake, text: &str, cancel: &AtomicBool) -> (Out, Speakers, Vec<String>) {
    let (sink, mut heard) = (Speakers::default(), Vec::new());
    let out = play(
        voice,
        Box::new(sink.clone()),
        &mut whole(text),
        cancel,
        &mut |text| heard.push(text),
    );
    (out, sink, heard)
}

const TWO: &str = "The first sentence is right here. And `this` is the second [one](https://x.y).";

#[test]
fn streamed_samples_are_batched_and_talking_over_them_stops_the_speakers() {
    let voice = Fake::new(
        |input, on| {
            while input() != Some(SpeakInput::End) {}
            on(SpeakEvent::Start { sample_rate: RATE });
            (0..10).for_each(|_| on(SpeakEvent::Pcm(vec![7; 80])));
            Ok(SpeakOutcome::Completed)
        },
        |_, _| unreachable!("the stream worked"),
    );
    let off = AtomicBool::new(false);
    let (out, sink, heard) = run(&voice, TWO, &off);
    assert_eq!(out, Ok(()));
    let played: Vec<Pcm> = sink.0.lock().unwrap().iter().flatten().cloned().collect();
    assert!(played.iter().all(|p| p.sample_rate == RATE));
    assert_eq!(played.iter().map(|p| p.samples.len()).sum::<usize>(), 800);
    // What was heard is reported in the words that were spoken.
    let want = [
        "",
        "The first sentence is right here.",
        "And this is the second one.",
    ];
    assert_eq!(heard, want);

    let voice = Fake::new(
        |_, on| {
            on(SpeakEvent::Start { sample_rate: RATE });
            on(SpeakEvent::Pcm(vec![7; 80_000]));
            Ok(SpeakOutcome::Completed)
        },
        |_, _| unreachable!(),
    );
    let (out, sink, _) = run(&voice, TWO, &AtomicBool::new(true));
    assert_eq!((out, sink.lengths()), (Ok(()), vec![Some(80_000), None]));
}

#[test]
fn a_voice_that_cannot_be_streamed_is_heard_as_clips_in_order() {
    let voice = Fake::clips(|text, _| Ok(tone(text.len())));
    let (out, sink, heard) = run(&voice, TWO, &AtomicBool::new(false));
    assert_eq!(out, Ok(()));
    let said = [
        "The first sentence is right here.",
        "And this is the second one.",
    ];
    assert_eq!(voice.asked(), said);
    assert_eq!(sink.lengths(), said.map(|s| Some(s.len())));
    assert_eq!(heard, ["", said[0], said[1]]);

    // So is one whose stream cannot even be opened, as on an older gateway.
    let voice = Fake::new(|_, _| Err("no such route".into()), |_, _| Ok(tone(9)));
    let (out, sink, _) = run(&voice, "Hello there.", &AtomicBool::new(false));
    assert_eq!((out, sink.lengths()), (Ok(()), vec![Some(9)]));
}

#[test]
fn talking_over_a_clip_drops_the_rest_at_once() {
    let long = "This is one of many sentences to say. ".repeat(20);
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    // The user speaks up while the third clip is fetched.
    let n = Mutex::new(0);
    let voice = Fake::clips(move |_, _| {
        *n.lock().unwrap() += 1;
        if *n.lock().unwrap() == 3 {
            flag.store(true, Ordering::Release);
        }
        Ok(tone(8_000))
    });
    let started = Instant::now();
    let (out, sink, _) = run(&voice, &long, &cancel);
    assert_eq!(out, Ok(()));
    assert_eq!(sink.lengths(), [Some(8_000), Some(8_000), None]);
    assert_eq!(voice.asked().len(), 3);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn clips_are_not_fetched_far_ahead_of_the_speakers() {
    let long = "This is one of many sentences to say. ".repeat(20);
    let voice = Fake::clips(|_, _| Ok(tone(4 * 8_000)));
    let cancel = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(400));
            cancel.store(true, Ordering::Release);
        });
        let voice = &voice;
        assert_eq!(run(voice, &long, &cancel).0, Ok(()));
    });
    assert_eq!(voice.asked().len(), 2);
}

#[test]
fn the_reason_a_voice_stays_silent_is_the_useful_one() {
    let off = AtomicBool::new(false);
    for (stream, clip, want) in [
        (Ok(SpeakOutcome::Canceled), "", Ok(())),
        (
            Ok(SpeakOutcome::Fallback(String::new())),
            "gateway status (400)",
            Err(NO_AUDIO_MSG),
        ),
        (
            Ok(SpeakOutcome::Fallback("no key".into())),
            "gateway status (400)",
            Err("no key"),
        ),
        (
            Ok(SpeakOutcome::Fallback("no key".into())),
            NO_DECODER_MSG,
            Err(NO_DECODER_MSG),
        ),
        (Err("socket closed".to_owned()), "io", Err("socket closed")),
    ] {
        let voice = Fake::new(move |_, _| stream.clone(), move |_, _| Err(clip.into()));
        let (out, ..) = run(&voice, "Hello there.", &off);
        assert_eq!(out, want.map_err(str::to_owned));
    }
    // A stream that broke off after it was heard is not started over.
    let voice = Fake::new(
        |_, on| {
            on(SpeakEvent::Start { sample_rate: RATE });
            on(SpeakEvent::Pcm(vec![7; 8_000]));
            Err("socket closed".into())
        },
        |_, _| Ok(tone(1)),
    );
    let (out, sink, _) = run(&voice, "Hello there.", &off);
    assert_eq!(out, Err("socket closed".to_owned()));
    assert_eq!(sink.lengths(), [Some(8_000), None]);
}

#[test]
fn a_paused_reply_is_said_up_to_its_last_sentence() {
    let mut asked = 0;
    let started = Instant::now();
    // The writer runs a tool between two sentences and never says when it will be back.
    let mut input = || {
        asked += 1;
        match asked {
            1 => Some(SpeakInput::Text("Let me check.".into())),
            _ if started.elapsed() > Duration::from_millis(900) => Some(SpeakInput::End),
            _ => None,
        }
    };
    let at = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&at);
    let voice = Fake::clips(move |_, _| {
        log.lock().unwrap().push(started.elapsed());
        Ok(tone(80))
    });
    let sink = Speakers::default();
    let off = AtomicBool::new(false);
    let out = play(&voice, Box::new(sink), &mut input, &off, &mut |_| {});
    assert_eq!(out, Ok(()));
    let at = at.lock().unwrap();
    assert!(
        at.len() == 1 && at[0] < Duration::from_millis(800),
        "{at:?}"
    );
}
#[test]
fn stopping_as_the_last_clip_plays_stops_the_sink_once() {
    let voice = Fake::clips(|_, _| Ok(tone(8000)));
    let cancel = AtomicBool::new(false);
    let sink = Speakers::default();
    let mut input = whole(TWO);
    let out = play(
        &voice,
        Box::new(sink.clone()),
        &mut input,
        &cancel,
        &mut |text| {
            if text.starts_with("And this") {
                cancel.store(true, Ordering::Release);
            }
        },
    );
    assert_eq!(out, Ok(()));
    assert!(cancel.load(Ordering::Acquire));
    assert_eq!(sink.lengths(), [Some(8000), Some(8000), None]);
}
