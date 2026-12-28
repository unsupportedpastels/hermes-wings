use super::*;
use wings_protocol::voice_prefs::LiveWords;
use wings_protocol::voice_text::StopPhrases;

const REPLY: &str = "The build finished in four minutes and every test passed.";

struct Rig(VoiceLoop);

#[path = "voice_sim_tests.rs"]
mod sim;

/// `ms` of audio at `level` on the speech meter.
fn audio(level: f32, ms: u64) -> Vec<i16> {
    vec![(level * 256.0 * 42.0) as i16; (ms * 16) as usize]
}

impl Rig {
    fn listening() -> Self {
        Self::with(VoicePrefs::default())
    }
    fn with(prefs: VoicePrefs) -> Self {
        let mut m = VoiceLoop::new(prefs, true);
        assert_eq!(m.start(), [Effect::OpenMic]);
        assert_eq!(
            m.status(),
            TalkStatus::Idle,
            "not listening before the mic opens"
        );
        assert!(m.mic_opened().is_empty());
        assert_eq!(m.status(), TalkStatus::Listening);
        Self(m)
    }
    fn hear(&mut self, level: f32, ms: u64) -> Vec<Effect> {
        audio(level, ms)
            .chunks(1_280)
            .flat_map(|f| self.0.frame(&Heard::raw(f.to_vec())))
            .filter(|e| !matches!(e, Effect::StreamPcm(_)))
            .collect()
    }
    /// Talks for a second and pauses; returns the take to transcribe.
    fn say(&mut self) -> u64 {
        let mut out = self.hear(0.5, 1_000);
        out.extend(self.hear(0.0, 1_400));
        out.iter()
            .find_map(|e| match e {
                Effect::Transcribe { take, .. } => Some(*take),
                _ => None,
            })
            .expect("a finished take")
    }
    fn said(&mut self, text: &str) -> Vec<Effect> {
        let take = self.say();
        assert_eq!(self.0.status(), TalkStatus::Transcribing);
        self.0.transcript(take, Ok(text.into()))
    }
    /// Asks something and brings the reply to the speakers.
    fn speaking() -> Self {
        let mut r = Self::listening();
        assert_eq!(r.said("how is the build"), [submit("how is the build")]);
        assert!(r.0.turn(true, None).is_empty());
        let spoken = r.0.turn(false, Some(REPLY.into()));
        assert_eq!(spoken, [Effect::Speak(REPLY.into()), Effect::SpeakEnd]);
        assert_eq!(r.0.status(), TalkStatus::Speaking);
        r.0.heard(REPLY);
        r
    }
    fn barges_in(&mut self) -> bool {
        self.hear(0.8, 640).contains(&Effect::StopSpeech)
    }
}

fn submit(text: &str) -> Effect {
    Effect::Submit(text.into())
}

#[test]
fn whole_loop_listens_thinks_speaks_and_listens_again() {
    let mut r = Rig::listening();
    // A long silence just keeps listening.
    assert_eq!(r.hear(0.01, 13_000), [Effect::StreamCancel]);
    assert_eq!(r.0.status(), TalkStatus::Listening);
    assert_eq!(r.said("how is the build"), [submit("how is the build")]);
    assert_eq!(r.0.status(), TalkStatus::Thinking);
    assert!(r.0.turn(true, None).is_empty());
    let out = r.0.turn(false, Some(REPLY.into()));
    assert_eq!(out, [Effect::Speak(REPLY.into()), Effect::SpeakEnd]);
    r.0.heard(REPLY);
    assert!(r.0.playback_ended(Ok(())).is_empty());
    assert_eq!(r.0.status(), TalkStatus::Listening);
    assert_eq!(
        r.said("and the tests on Windows"),
        [submit("and the tests on Windows")]
    );
}

#[test]
fn a_take_keeps_the_words_before_the_trigger_and_ends_after_the_pause() {
    let mut r = Rig::listening();
    assert!(r.hear(0.05, 480).is_empty());
    let out = r.hear(0.5, 800);
    let Some(Effect::StreamStart { take, pcm }) = out.first() else {
        panic!("{out:?}");
    };
    assert!(pcm.len() >= 480 * 16, "pre-roll is part of the take");
    // 1.25 s of quiet ends it; less does not.
    assert!(r.hear(0.0, 1_200).is_empty());
    let out = r.hear(0.0, 160);
    assert!(matches!(&out[..], [Effect::Transcribe { take: t, pcm }]
            if t == take && pcm.len() >= (480 + 800 + 1_200) * 16));
}

#[test]
fn streamed_audio_has_no_gaps_and_live_words_shorten_the_pause() {
    let prefs = VoicePrefs {
        conversation_words: LiveWords::Stream,
        ..VoicePrefs::default()
    };
    let mut r = Rig::with(prefs);
    let (mut streamed, mut clip) = (Vec::new(), Vec::new());
    for (n, frame) in audio(0.5, 800).chunks(1_280).enumerate() {
        let mut frame = frame.to_vec();
        frame[0] = 9_000 + n as i16;
        for e in r.0.frame(&Heard::raw(frame)) {
            match e {
                Effect::StreamStart { take, pcm } => {
                    streamed = pcm;
                    r.0.partial(take, "what time is it".into());
                }
                Effect::StreamPcm(pcm) => streamed.extend(pcm),
                other => panic!("{other:?}"),
            }
        }
    }
    assert_eq!(r.0.words(), "what time is it");
    for frame in audio(0.0, 720).chunks(1_280) {
        for e in r.0.frame(&Heard::raw(frame.to_vec())) {
            match e {
                Effect::StreamPcm(pcm) => streamed.extend(pcm),
                Effect::Transcribe { pcm, .. } => clip = pcm,
                other => panic!("{other:?}"),
            }
        }
    }
    assert!(!clip.is_empty(), "a finished question ends after 600 ms");
    assert_eq!(streamed, clip);
}

#[test]
fn talking_over_a_reply_cuts_it_and_submits_the_words() {
    let mut r = Rig::speaking();
    assert!(r.hear(0.0, 640).is_empty());
    assert!(r.barges_in());
    let out = r.hear(0.0, 1_400);
    let [Effect::Transcribe { take, pcm }] = &out[..] else {
        panic!("{out:?}");
    };
    assert!(pcm.len() > 1_000 * 16, "the first words are kept");
    let take = *take;
    assert!(r.0.playback_ended(Ok(())).is_empty(), "already stopped");
    let out = r.0.transcript(take, Ok("what about Windows".into()));
    assert_eq!(out, [submit("what about Windows")]);
}

#[test]
fn hermes_never_answers_its_own_voice() {
    // Loud speakers: the bleed measured at the start of playback stays below the trigger.
    let mut r = Rig::speaking();
    assert!(r.hear(0.6, 6_000).is_empty());
    assert_eq!(r.0.status(), TalkStatus::Speaking);

    // Bleed that does trip it is recognized by its text and never submitted.
    let mut r = Rig::speaking();
    assert!(r.hear(0.0, 640).is_empty());
    assert!(r.barges_in());
    let out = r.hear(0.0, 1_400);
    let [Effect::Transcribe { take, .. }] = out[..] else {
        panic!("{out:?}");
    };
    let heard = "in four minutes and every test past";
    assert!(r.0.transcript(take, Ok(heard.into())).is_empty());
    assert_eq!(r.0.status(), TalkStatus::Listening);

    // So is the end of a reply caught by the next take.
    let mut r = Rig::speaking();
    assert!(r.0.playback_ended(Ok(())).is_empty());
    assert!(r.said("and every test passed").is_empty());
    assert_eq!(r.0.status(), TalkStatus::Listening);
    // The same words long after the reply are the user's.
    assert_eq!(r.hear(0.0, 6_000), []);
    assert_eq!(
        r.said("and every test passed"),
        [submit("and every test passed")]
    );
}

#[test]
fn a_cough_or_the_barge_in_setting_does_not_interrupt() {
    let mut r = Rig::speaking();
    assert!(r.hear(0.0, 640).is_empty());
    assert!(r.hear(0.8, 160).is_empty());
    assert!(r.hear(0.0, 640).is_empty());

    let off = VoicePrefs {
        barge_in: false,
        ..VoicePrefs::default()
    };
    let mut r = Rig::speaking();
    r.0.set_prefs(off);
    assert!(r.hear(0.0, 640).is_empty() && !r.barges_in());
}

#[test]
fn words_during_a_running_turn_join_it_or_interrupt_it() {
    let thinking = || {
        let mut r = Rig::listening();
        r.said("research this");
        r.0.turn(true, None);
        assert!(r.hear(0.0, 640).is_empty());
        assert!(r.barges_in());
        let out = r.hear(0.0, 1_400);
        let [Effect::Transcribe { take, .. }] = out[..] else {
            panic!("{out:?}");
        };
        (r, take)
    };
    let (mut r, take) = thinking();
    let words = "also check Windows";
    let out = r.0.transcript(take, Ok(words.into()));
    assert_eq!(out, [Effect::Aside(words.into())]);
    assert!(r.0.aside_result(true).is_empty());
    let out = r.0.turn(false, Some("Both are fine.".into()));
    assert_eq!(
        out,
        [Effect::Speak("Both are fine.".into()), Effect::SpeakEnd]
    );

    // A turn that takes no words is interrupted, and they go out once it stopped.
    let (mut r, take) = thinking();
    r.0.transcript(take, Ok(words.into()));
    assert_eq!(r.0.aside_result(false), [Effect::Interrupt]);
    assert_eq!(r.0.turn(false, None), [submit(words)]);

    // One that never stops leaves them in the draft.
    let (mut r, take) = thinking();
    r.0.transcript(take, Ok(words.into()));
    r.0.aside_result(false);
    assert_eq!(r.hear(0.0, 5_200), [Effect::Park(words.into())]);

    // The answer arrives while the user is only making noise: it is still spoken.
    let (mut r, take) = thinking();
    assert!(r.0.turn(false, Some(REPLY.into())).is_empty());
    let out = r.0.transcript(take, Ok(String::new()));
    assert_eq!(out, [Effect::Speak(REPLY.into()), Effect::SpeakEnd]);
}

#[test]
fn spoken_stop_ends_only_when_nothing_follows() {
    let ended = |out: &[Effect]| out.last() == Some(&Effect::Ended);
    let mut r = Rig::listening();
    assert!(r.said("Stop.").is_empty());
    assert_eq!(
        r.said("actually what time is it"),
        [submit("actually what time is it")]
    );

    let mut r = Rig::listening();
    r.said("Stop.");
    assert!(ended(&r.hear(0.0, 1_600)));

    let mut r = Rig::listening();
    r.said("Stop.");
    assert!(ended(&r.said("stop")));

    let off = VoicePrefs {
        stop: StopPhrases::Off,
        ..VoicePrefs::default()
    };
    assert_eq!(Rig::with(off).said("stop"), [submit("stop")]);
}

#[test]
fn mute_closes_the_microphone_and_unmute_listens_again() {
    let mut r = Rig::listening();
    r.hear(0.5, 400);
    assert!(r.0.toggle_mute().contains(&Effect::CloseMic));
    assert!(r.0.muted() && r.0.status() == TalkStatus::Idle);
    assert!(
        r.hear(0.9, 2_000).is_empty(),
        "nothing is heard while muted"
    );
    // A microphone that opens after Mute closes again.
    assert_eq!(r.0.mic_opened(), [Effect::CloseMic]);
    assert_eq!(r.0.toggle_mute(), [Effect::OpenMic]);
    assert!(r.0.mic_opened().is_empty());
    assert_eq!(r.0.status(), TalkStatus::Listening);

    // A reply keeps playing while muted, and nothing interrupts it.
    let mut r = Rig::speaking();
    let out = r.0.toggle_mute();
    assert!(!out.contains(&Effect::StopSpeech) && out.contains(&Effect::CloseMic));
    assert!(!r.barges_in());
    assert!(r.0.playback_ended(Ok(())).is_empty());
    assert_eq!(r.0.status(), TalkStatus::Idle);
}

#[test]
fn errors_are_told_and_the_loop_goes_on() {
    let mut r = Rig::listening();
    let take = r.say();
    let out = r.0.transcript(take, Err("no key".into()));
    assert_eq!(
        out,
        [Effect::Notify(Notice::Transcription("no key".into()))]
    );
    assert_eq!(r.0.status(), TalkStatus::Listening);

    let mut r = Rig::speaking();
    let out = r.0.playback_ended(Err("no voice".into()));
    assert_eq!(out, [Effect::Notify(Notice::Playback("no voice".into()))]);
    assert_eq!(r.0.status(), TalkStatus::Listening);

    let mut r = Rig::listening();
    r.said("hello there");
    r.0.turn(true, None);
    assert!(
        r.0.turn(false, None).is_empty(),
        "a failed turn says nothing"
    );
    assert_eq!(r.0.status(), TalkStatus::Listening);

    let mut r = Rig::listening();
    r.said("hello there");
    let out = r.0.submit_failed("hello there".into());
    assert_eq!(out, [Effect::Park("hello there".into())]);
    assert_eq!(r.0.status(), TalkStatus::Listening);
}

#[test]
fn a_lost_microphone_is_reopened_once_then_ends() {
    let gone = MicFault::Device(AudioInError::Unavailable);
    let mut r = Rig::listening();
    r.hear(0.5, 800);
    let out = r.0.mic_fault(&gone);
    assert!(matches!(
        out[..],
        [Effect::CloseMic, Effect::Transcribe { .. }]
    ));

    let mut r = Rig::listening();
    let out = r.0.mic_fault(&gone);
    assert_eq!(
        out,
        [Effect::CloseMic, Effect::StreamCancel, Effect::OpenMic]
    );
    let out = r.0.mic_fault(&gone);
    assert_eq!(
        out[0],
        Effect::Notify(Notice::Mic(AudioInError::Unavailable))
    );
    assert_eq!(out.last(), Some(&Effect::Ended));

    let mut r = Rig::listening();
    let out = r.0.mic_fault(&MicFault::Device(AudioInError::Denied));
    assert_eq!(out[0], Effect::Notify(Notice::Mic(AudioInError::Denied)));
    assert_eq!(out.last(), Some(&Effect::Ended));
    // Sleep is not an error.
    let out = Rig::listening().0.mic_fault(&MicFault::Slept);
    assert!(out.contains(&Effect::CloseMic) && !matches!(out[0], Effect::Notify(_)));
}

#[test]
fn without_a_speaker_replies_stay_in_the_chat_and_that_is_said_once() {
    let mut r = Rig::listening();
    r.0.can_speak = false;
    for told in [true, false] {
        r.said("hello there");
        r.0.turn(true, None);
        let out = r.0.turn(false, Some(REPLY.into()));
        assert_eq!(out.contains(&Effect::Notify(Notice::NoSpeech)), told);
        assert_eq!(r.0.status(), TalkStatus::Listening);
    }
}

#[test]
fn a_chat_that_is_already_working_is_not_listened_to_yet() {
    let mut m = VoiceLoop::new(VoicePrefs::default(), true);
    m.turn(true, None);
    m.start();
    m.mic_opened();
    assert_eq!(m.status(), TalkStatus::Thinking);
    // Its answer was not asked for by voice, so it is not read out.
    assert!(m.turn(false, Some(REPLY.into())).is_empty());
    assert_eq!(m.status(), TalkStatus::Listening);
}

#[test]
fn late_answers_after_the_end_do_nothing() {
    let mut r = Rig::listening();
    let take = r.say();
    assert_eq!(r.0.end().last(), Some(&Effect::Ended));
    assert!(r.0.end().is_empty());
    assert!(r.0.transcript(take, Ok("hello".into())).is_empty());
    assert!(r.0.turn(false, Some(REPLY.into())).is_empty());
    assert_eq!(r.0.mic_opened(), [Effect::CloseMic]);
}

/// A conversation whose question is being answered.
fn asked() -> Rig {
    let mut r = Rig::listening();
    assert_eq!(r.said("how is the build"), [submit("how is the build")]);
    assert!(r.0.turn(true, None).is_empty());
    r
}

fn more(text: &str) -> Effect {
    Effect::SpeakMore(text.into())
}

#[test]
fn a_reply_is_spoken_in_order_while_it_is_written() {
    let mut r = asked();
    assert!(r.0.reply_grew("```sh").is_empty(), "nothing to say yet");
    let mut text = "```sh\nls\n```\nFirst".to_owned();
    assert_eq!(r.0.reply_grew(&text), [Effect::Speak(text.clone())]);
    assert_eq!(r.0.status(), TalkStatus::Speaking);
    assert!(r.0.reply_grew(&text).is_empty(), "nothing new");
    for piece in [" part.", " Second", " part."] {
        text.push_str(piece);
        assert_eq!(r.0.reply_grew(&text), [more(piece)]);
    }
    text.push_str(" Last.");
    let end = r.0.turn(false, Some(text.clone()));
    assert_eq!(end, [more(" Last."), Effect::SpeakEnd]);
    assert_eq!(r.0.status(), TalkStatus::Speaking);
    assert!(r.0.playback_ended(Ok(())).is_empty());
    assert_eq!(r.0.status(), TalkStatus::Listening);
}

#[test]
fn a_rewritten_reply_goes_on_after_the_last_words_told() {
    let mut r = asked();
    let first = "One two three four five six seven eight nine ten eleven twelve";
    assert_eq!(r.0.reply_grew(first).len(), 1);
    let rewritten = format!("Zero. {first} thirteen");
    assert_eq!(r.0.reply_grew(&rewritten), [more(" thirteen")]);
    // Nothing in common: it is not read from the top again.
    assert!(r.0.reply_grew("Something else entirely.").is_empty());
}

#[test]
fn stopping_the_turn_stops_the_voice() {
    let mut r = asked();
    r.0.reply_grew("A long story begins");
    assert_eq!(r.0.turn(false, None), [Effect::StopSpeech]);
    assert_eq!(r.0.status(), TalkStatus::Listening);
}

#[test]
fn a_voice_that_fails_is_reported_once_per_reply() {
    let mut r = asked();
    r.0.reply_grew("The first sentence.");
    let failed = r.0.playback_ended(Err("no voice".into()));
    assert_eq!(
        failed,
        [Effect::Notify(Notice::Playback("no voice".into()))]
    );
    assert_eq!(r.0.status(), TalkStatus::Thinking);
    assert!(r.0.reply_grew("The first sentence. And more.").is_empty());
    assert!(
        r.0.turn(false, Some("The first sentence. And more.".into()))
            .is_empty()
    );
    assert_eq!(r.0.status(), TalkStatus::Listening);
    // The next reply gets another chance.
    assert_eq!(r.said("again"), [submit("again")]);
    assert!(r.0.turn(true, None).is_empty());
    assert_eq!(r.0.reply_grew("Hello.").len(), 1);
}

#[test]
fn talking_over_a_streaming_reply_drops_the_rest_and_the_answer_replaces_it() {
    let mut r = asked();
    let story = "Let me tell you the whole long story of the build.";
    r.0.reply_grew(story);
    r.0.heard("Let me tell you");
    r.hear(0.0, 640);
    assert!(r.barges_in());
    // Text that arrives while the user talks is not spoken.
    assert!(r.0.reply_grew(&format!("{story} It goes on.")).is_empty());
    let mut out = r.hear(0.0, 1_440);
    let take = out.drain(..).find_map(|e| match e {
        Effect::Transcribe { take, .. } => Some(take),
        _ => None,
    });
    let said = "just the short version please";
    let out = r.0.transcript(take.unwrap(), Ok(said.into()));
    assert_eq!(out, [Effect::Aside(said.into())]);
    assert!(r.0.reply_grew(&format!("{story} It goes on.")).is_empty());
    assert!(r.0.aside_result(true).is_empty());
    // The answer comes as text of its own.
    let short = "It passed.";
    assert_eq!(r.0.reply_grew(short), [Effect::Speak(short.into())]);
    assert_eq!(r.0.turn(false, Some(short.into())), [Effect::SpeakEnd]);
}

#[test]
fn an_echo_is_compared_with_what_was_really_spoken() {
    let barge = |words: &str| {
        let mut r = asked();
        r.0.reply_grew("The build finished in four minutes. You should merge the branch now.");
        r.0.heard("The build finished in four minutes.");
        r.hear(0.0, 640);
        assert!(r.barges_in());
        let out = r.hear(0.0, 1_440);
        let take = out.iter().find_map(|e| match e {
            Effect::Transcribe { take, .. } => Some(*take),
            _ => None,
        });
        r.0.transcript(take.unwrap(), Ok(words.into()))
    };
    assert_eq!(barge("the build finished in four minutes"), []);
    // The user says it first: Hermes had not got there yet.
    let user = "you should merge the branch now";
    assert_eq!(barge(user), [Effect::Aside(user.into())]);
}
