//! Plays one reply, for the conversation and for reading aloud alike. Runs on its own thread.
//!
//! The gateway normally streams samples. When it cannot do that for the chosen voice, the reply
//! is fetched as encoded clips, sentence by sentence, and decoded here. Either way the sentences
//! are reported as they are heard, so an echo of them can be told from the user.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use wings_platform::audio_decode::{DecodeError, decode};
use wings_platform::audio_out::{AudioSink, Pcm};
use wings_protocol::api::Connection;
use wings_protocol::speech_clip::fetch_clip;
use wings_protocol::speech_text::{Sentences, speakable};
use wings_protocol::tts::{SpeakEvent, SpeakInput, SpeakOutcome, speak_stream};

pub(crate) type Out = Result<(), String>;

pub(crate) const NO_OUTPUT_MSG: &str = "Audio output is not available on this computer";
pub(super) const NO_AUDIO_MSG: &str = "The server could not turn this reply into speech";
const NO_DECODER_MSG: &str =
    "This voice sends compressed audio. Install ffmpeg, GStreamer or mpg123 to hear it";
const UNREADABLE_MSG: &str = "This voice sends audio this computer cannot play";
const DAMAGED_MSG: &str = "The voice sent audio that could not be read";
const TOO_LONG_MSG: &str = "The voice sent more audio than can be played";
const POLL: Duration = Duration::from_millis(50);
/// Start-up cost of one queued buffer where each buffer is its own player run.
const BUFFER_GRACE: Duration = Duration::from_millis(150);
/// Longest any device holds on to sound after taking it.
const DEVICE_TAIL: Duration = Duration::from_millis(200);
/// Samples held back for a fuller buffer are played once the stream pauses this long.
const PAUSE: Duration = Duration::from_millis(200);
/// How far ahead of the speakers clips are fetched. Talking over the reply wastes the rest.
const AHEAD: Duration = Duration::from_secs(6);
/// A finished sentence is said after this pause, even while a tool runs.
const SENTENCE_PAUSE: Duration = Duration::from_millis(500);
/// Faster than any voice talks, so a streamed sentence counts as heard no later than it is.
const CHARS_PER_SECOND: f64 = 30.0;

/// Where speech comes from.
pub(super) trait Voice {
    fn stream(
        &self,
        input: &mut dyn FnMut() -> Option<SpeakInput>,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(SpeakEvent),
    ) -> Result<SpeakOutcome, String>;
    fn clip(&self, text: &str, cancel: &AtomicBool) -> Clip;
}

type Clip = Result<Pcm, String>;

/// The voice the gateway has configured for `profile`.
pub(super) struct Gateway<'a> {
    pub(super) conn: &'a Connection,
    pub(super) profile: Option<&'a str>,
}

impl Voice for Gateway<'_> {
    fn stream(
        &self,
        input: &mut dyn FnMut() -> Option<SpeakInput>,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(SpeakEvent),
    ) -> Result<SpeakOutcome, String> {
        speak_stream(self.conn, self.profile, input, cancel, on_event).map_err(|e| e.to_string())
    }

    fn clip(&self, text: &str, cancel: &AtomicBool) -> Clip {
        let clip = fetch_clip(self.conn, self.profile, text, cancel);
        let clip = clip.map_err(|e| e.to_string())?;
        decode(&clip, cancel).map_err(|e| why(e).to_owned())
    }
}

const fn why(error: DecodeError) -> &'static str {
    match error {
        DecodeError::NoDecoder => NO_DECODER_MSG,
        DecodeError::Unsupported => UNREADABLE_MSG,
        DecodeError::Damaged => DAMAGED_MSG,
        DecodeError::TooLong => TOO_LONG_MSG,
    }
}

/// Queues samples in buffers large enough to play without gaps and tracks when they finish.
struct Player<'a> {
    sink: Box<dyn AudioSink>,
    /// Told each sentence when it is heard. The first call may be empty: sound has started.
    heard: &'a mut dyn FnMut(String),
    rate: u32,
    batch: Vec<i16>,
    fed: Instant,
    until: Instant,
    started: bool,
    refused: bool,
    captions: VecDeque<(Instant, String)>,
    next_caption: Instant,
}

impl<'a> Player<'a> {
    fn new(sink: Box<dyn AudioSink>, heard: &'a mut dyn FnMut(String)) -> Self {
        let now = Instant::now();
        Self {
            sink,
            heard,
            rate: 0,
            batch: Vec::new(),
            fed: now,
            until: now,
            started: false,
            refused: false,
            captions: VecDeque::new(),
            next_caption: now,
        }
    }

    fn push(&mut self, event: SpeakEvent) {
        match event {
            SpeakEvent::Start { sample_rate } => self.rate = sample_rate,
            SpeakEvent::Pcm(samples) => {
                self.batch.extend(samples);
                self.fed = Instant::now();
                let per_second = if self.sink.gapless() { 10 } else { 1 };
                if self.batch.len() >= (self.rate / per_second) as usize {
                    self.flush();
                }
            }
        }
        self.tick();
    }

    fn flush(&mut self) {
        if self.batch.is_empty() || self.rate == 0 || self.refused {
            return;
        }
        let samples = std::mem::take(&mut self.batch);
        let length = Duration::from_secs_f64(samples.len() as f64 / f64::from(self.rate));
        let now = Instant::now();
        self.until = self.until.max(now) + length;
        if !self.sink.gapless() {
            self.until += BUFFER_GRACE;
        }
        let sample_rate = self.rate;
        self.refused = !self.sink.play(Pcm {
            sample_rate,
            samples,
        });
        if !self.refused && !std::mem::replace(&mut self.started, true) {
            // Sentences sent before there was sound count from here.
            if let Some(waited) = self.captions.front().map(|c| now - c.0.min(now)) {
                self.captions.iter_mut().for_each(|c| c.0 += waited);
                self.next_caption += waited;
            }
            (self.heard)(String::new());
        }
    }

    /// Notes a sentence whose samples come without saying which words they are.
    fn caption(&mut self, sentence: &str) {
        let text = speakable(sentence);
        if !text.is_empty() {
            let at = self.next_caption.max(Instant::now());
            let length = text.chars().count() as f64 / CHARS_PER_SECOND;
            self.next_caption = at + Duration::from_secs_f64(length);
            self.captions.push_back((at, text));
        }
    }

    fn play_clip(&mut self, pcm: Pcm, text: String) {
        self.captions
            .push_back((self.until.max(Instant::now()), text));
        (self.rate, self.batch) = (pcm.sample_rate, pcm.samples);
        self.flush();
        self.tick();
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if now >= self.until && now >= self.fed + PAUSE {
            self.flush();
        }
        while self.started && self.captions.front().is_some_and(|c| c.0 <= now) {
            let (_, text) = self
                .captions
                .pop_front()
                .unwrap_or_else(|| (now, String::new()));
            (self.heard)(text);
        }
    }

    /// Plays what is left and waits for it, since dropping the sink cuts playback.
    fn finish(&mut self, cancel: &AtomicBool) -> Out {
        self.flush();
        if self.refused {
            return Err(NO_OUTPUT_MSG.to_owned());
        }
        // The device is still playing what it took last.
        self.until += DEVICE_TAIL;
        while Instant::now() < self.until {
            if cancel.load(Ordering::Acquire) {
                self.sink.stop();
                return Ok(());
            }
            self.tick();
            std::thread::sleep(POLL.min(self.until.saturating_duration_since(Instant::now())));
        }
        for (_, text) in self.captions.drain(..) {
            (self.heard)(text);
        }
        Ok(())
    }
}

/// Speaks what `input` hands over until it returns [`SpeakInput::End`], and returns when that has
/// been heard. Setting `cancel` cuts the sound and drops the rest.
pub(super) fn play(
    voice: &dyn Voice,
    sink: Box<dyn AudioSink>,
    input: &mut dyn FnMut() -> Option<SpeakInput>,
    cancel: &AtomicBool,
    heard: &mut dyn FnMut(String),
) -> Out {
    let player = RefCell::new(Player::new(sink, heard));
    let (mut said, mut ended) = (String::new(), false);
    let mut captions = Sentences::default();
    let out = {
        let mut feed = || {
            let next = input();
            let mut player = player.borrow_mut();
            match &next {
                Some(SpeakInput::Text(text)) => {
                    said.push_str(text);
                    let sentences = captions.push(text);
                    sentences.iter().for_each(|s| player.caption(s));
                }
                Some(SpeakInput::End) => {
                    ended = true;
                    captions.flush().iter().for_each(|s| player.caption(s));
                }
                None => {}
            }
            player.tick();
            next
        };
        voice.stream(&mut feed, cancel, &mut |event| {
            player.borrow_mut().push(event);
        })
    };
    let mut player = player.into_inner();
    let reason = match out {
        Ok(SpeakOutcome::Completed) => return player.finish(cancel),
        Ok(SpeakOutcome::Canceled) => {
            player.sink.stop();
            return Ok(());
        }
        // What was heard is not said again.
        Err(why) if player.started => {
            player.sink.stop();
            return Err(why);
        }
        Ok(SpeakOutcome::Fallback(why)) if why.is_empty() => NO_AUDIO_MSG.to_owned(),
        Ok(SpeakOutcome::Fallback(why)) | Err(why) => why,
    };
    player.captions.clear();
    player.batch.clear();
    let left = Left {
        said,
        ended,
        reason,
    };
    let out = play_clips(voice, &mut player, left, input, cancel);
    if out.is_err() || cancel.load(Ordering::Acquire) {
        player.sink.stop();
        return out;
    }
    // The drain owns cancellation once all clips have been queued.
    player.finish(cancel)
}

/// What the stream took in before it gave up.
struct Left {
    said: String,
    ended: bool,
    reason: String,
}

fn play_clips(
    voice: &dyn Voice,
    player: &mut Player<'_>,
    left: Left,
    input: &mut dyn FnMut() -> Option<SpeakInput>,
    cancel: &AtomicBool,
) -> Out {
    let mut cut = Sentences::default();
    let mut queue: VecDeque<String> = cut.push(&left.said).into();
    let (mut ended, mut quiet_since) = (left.ended, Instant::now());
    while !cancel.load(Ordering::Acquire) {
        while !ended && let Some(next) = input() {
            quiet_since = Instant::now();
            match next {
                SpeakInput::Text(text) => queue.extend(cut.push(&text)),
                SpeakInput::End => ended = true,
            }
        }
        if ended || (quiet_since.elapsed() >= SENTENCE_PAUSE && cut.rests_on_a_sentence()) {
            queue.extend(cut.flush());
        }
        player.tick();
        let ahead = player.until.saturating_duration_since(Instant::now());
        if ahead > AHEAD {
            std::thread::sleep(POLL);
            continue;
        }
        let Some(sentence) = queue.pop_front() else {
            if ended {
                return Ok(());
            }
            std::thread::sleep(POLL);
            continue;
        };
        let text = speakable(&sentence);
        if text.is_empty() {
            continue;
        }
        match voice.clip(&text, cancel) {
            Ok(_) | Err(_) if cancel.load(Ordering::Acquire) => return Ok(()),
            Ok(pcm) => player.play_clip(pcm, text),
            // The stream already said why this voice does not work.
            Err(why) => return Err(better_reason(why, &left.reason)),
        }
        if player.refused {
            return Err(NO_OUTPUT_MSG.to_owned());
        }
    }
    Ok(())
}

/// A clip that arrived but cannot be played is the user's to fix; otherwise the gateway knows best.
fn better_reason(clip: String, stream: &str) -> String {
    let local = [NO_DECODER_MSG, UNREADABLE_MSG, DAMAGED_MSG, TOO_LONG_MSG];
    if local.contains(&clip.as_str()) {
        clip
    } else {
        stream.to_owned()
    }
}

#[cfg(test)]
#[path = "speech_play_tests.rs"]
mod tests;
