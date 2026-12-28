//! Turns the raw microphone signal into the user's voice: removes what Wings itself is playing,
//! steady noise and rumble, and says where someone is speaking.

use earshot::Detector;
use sonora::{AudioProcessing, StreamConfig};

pub use crate::audio_ref::FRAME;
use crate::audio_ref::MIC_RATE;
use crate::voice_tuning;

/// Samples behind one speech score: 16 ms.
pub const WINDOW: usize = earshot::FRAME_SIZE;
/// Windows handed over together.
const WINDOWS: usize = 2;
/// Sound from the speakers is still in the room this long after it was played.
const ECHO_FRAMES: u32 = 60;
/// Reference samples below this are not audible.
const AUDIBLE: i32 = 8;

/// 32 ms of microphone sound.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Heard {
    /// The recording to transcribe.
    pub samples: Vec<i16>,
    /// The cleaned signal, which loudness is measured on. Empty when cleaning failed.
    pub clean: Vec<i16>,
    /// How much each [`WINDOW`] sounds like speech, 0 to 1. Empty when cleaning failed.
    pub speech: Vec<f32>,
}

impl Heard {
    /// Sound that was not cleaned: the caller falls back to judging by loudness alone.
    pub fn raw(samples: Vec<i16>) -> Self {
        Self {
            samples,
            ..Self::default()
        }
    }
}

/// The canceller would not take a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused;

/// Cleans 10 ms at a time. Not for an audio callback: run it on a worker.
pub struct Cleaner {
    processing: Box<AudioProcessing>,
    detector: Box<Detector>,
    clean: Vec<i16>,
    samples: Vec<i16>,
    /// Frames until the last thing played has died away.
    echo: u32,
    /// How much of the recording is taken from the cleaned signal, 0 to 1.
    blend: f32,
}

impl std::fmt::Debug for Cleaner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cleaner").finish_non_exhaustive()
    }
}

impl Default for Cleaner {
    fn default() -> Self {
        Self::new()
    }
}

impl Cleaner {
    pub fn new() -> Self {
        let stream = StreamConfig::new(MIC_RATE, 1);
        let processing = AudioProcessing::builder()
            .config(voice_tuning::processing())
            .echo_canceller3_config(voice_tuning::echo())
            .capture_config(stream)
            .render_config(stream)
            .build();
        Self {
            processing: Box::new(processing),
            detector: Detector::default_boxed(),
            clean: Vec::with_capacity(WINDOW * WINDOWS + FRAME),
            samples: Vec::with_capacity(WINDOW * WINDOWS + FRAME),
            echo: 0,
            blend: 0.0,
        }
    }

    /// Takes 10 ms from the microphone and the 10 ms that were played before it. Returns sound
    /// every 32 ms, or an error when the canceller refuses the frame.
    pub fn push(
        &mut self,
        mic: &[i16; FRAME],
        played: &[i16; FRAME],
    ) -> Result<Option<Heard>, Refused> {
        let (mut clean, mut unused) = ([0; FRAME], [0; FRAME]);
        let run = &mut self.processing;
        run.process_render_i16(played, &mut unused)
            .map_err(|_| Refused)?;
        // The reference is already in step; the canceller finds what delay is left.
        run.set_stream_delay_ms(0).map_err(|_| Refused)?;
        run.process_capture_i16(mic, &mut clean)
            .map_err(|_| Refused)?;
        let audible = played.iter().any(|&s| i32::from(s).abs() > AUDIBLE);
        self.echo = if audible {
            ECHO_FRAMES
        } else {
            self.echo.saturating_sub(1)
        };
        self.record(mic, &clean);
        self.clean.extend(clean);
        if self.clean.len() < WINDOW * WINDOWS {
            return Ok(None);
        }
        let take = |from: &mut Vec<i16>| from.drain(..WINDOW * WINDOWS).collect::<Vec<_>>();
        let (clean, samples) = (take(&mut self.clean), take(&mut self.samples));
        let (windows, _) = clean.as_chunks::<WINDOW>();
        let speech = windows
            .iter()
            .map(|w| self.detector.predict(*w).as_f32())
            .collect();
        Ok(Some(Heard {
            samples,
            clean,
            speech,
        }))
    }

    /// Recognizers are trained on unprocessed speech, and cleaning always costs some of the
    /// voice. So the recording stays raw, except while Hermes can be heard in it: its words would
    /// be transcribed as the user's.
    fn record(&mut self, mic: &[i16; FRAME], clean: &[i16; FRAME]) {
        let target = if self.echo > 0 { 1.0 } else { 0.0 };
        let step = (target - self.blend) / FRAME as f32;
        for (raw, clean) in mic.iter().zip(clean) {
            self.blend += step;
            let (raw, clean) = (f32::from(*raw), f32::from(*clean));
            self.samples.push((raw + (clean - raw) * self.blend) as i16);
        }
        self.blend = target;
    }
}

#[cfg(test)]
#[path = "voice_clean_tests.rs"]
mod tests;
