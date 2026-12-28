//! One open microphone: frames, loudness, and the reasons a capture ends by itself.

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use wings_platform::audio_in::AudioInError;
use wings_platform::voice_capture::VoiceCapture;
use wings_platform::voice_clean::Heard;

use crate::voice_barge::Reading;

/// Samples behind one loudness reading (16 ms at 16 kHz).
pub(crate) const LEVEL_WINDOW: usize = 256;
/// Desktop's meter scale: RMS in 8-bit units over 42.
const LEVEL_SCALE: f32 = 42.0;
const POLL: Duration = Duration::from_millis(200);
/// A live microphone always sends frames; this much silence from the device means it is gone.
const STALL_POLLS: u32 = 15;
/// The clock jumps by the length of the nap when the computer wakes up.
pub(crate) const SLEEP_GAP: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MicFault {
    Device(AudioInError),
    /// The computer slept while the microphone was open.
    Slept,
}

pub(crate) type MicFrame = Result<Heard, MicFault>;

/// Dropping this closes the microphone.
pub(crate) struct Mic {
    pub(crate) frames: async_channel::Receiver<MicFrame>,
    _open: Box<dyn Any + Send>,
}

impl std::fmt::Debug for Mic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Mic")
    }
}

struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Mic {
    pub(crate) fn new(frames: async_channel::Receiver<MicFrame>, open: impl Any + Send) -> Self {
        Self {
            frames,
            _open: Box::new(open),
        }
    }

    /// A worker that disappeared without reporting a fault lost its device too.
    pub(crate) async fn next_frame(frames: &async_channel::Receiver<MicFrame>) -> MicFrame {
        frames
            .recv()
            .await
            .unwrap_or(Err(MicFault::Device(AudioInError::Unavailable)))
    }

    /// Opens the default microphone. Blocks while the device starts.
    pub(crate) fn open() -> Result<Self, AudioInError> {
        let mut capture = VoiceCapture::open()?;
        let (tx, frames) = async_channel::unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("wings-voice-mic".into())
            .spawn(move || pump(|| capture.next(POLL), &flag, &tx))
            .map_err(|_| AudioInError::Unavailable)?;
        Ok(Self::new(frames, StopOnDrop(stop)))
    }
}

/// Tracks missing frames and clock jumps between two reads.
#[derive(Debug)]
struct Watch {
    seen: SystemTime,
    quiet: u32,
}

impl Watch {
    fn check(&mut self, now: SystemTime, got_frame: bool) -> Option<MicFault> {
        let gap = now.duration_since(self.seen).unwrap_or_default();
        self.seen = now;
        self.quiet = if got_frame { 0 } else { self.quiet + 1 };
        if gap >= SLEEP_GAP {
            Some(MicFault::Slept)
        } else if self.quiet >= STALL_POLLS {
            Some(MicFault::Device(AudioInError::Unavailable))
        } else {
            None
        }
    }
}

fn pump(
    mut next: impl FnMut() -> Result<Option<Heard>, AudioInError>,
    stop: &AtomicBool,
    tx: &async_channel::Sender<MicFrame>,
) {
    let mut watch = Watch {
        seen: SystemTime::now(),
        quiet: 0,
    };
    while !stop.load(Ordering::Acquire) {
        let read = next();
        let got = !matches!(read, Ok(None));
        let frame = read.map_err(MicFault::Device).transpose();
        let fault = watch.check(SystemTime::now(), got).map(Err);
        let Some(frame) = fault.or(frame) else {
            continue;
        };
        let last = frame.is_err();
        if tx.send_blocking(frame).is_err() || last {
            return;
        }
    }
}

/// Loudness of one window on Desktop's 0–1 meter, so its speech thresholds apply unchanged.
pub(crate) fn level(window: &[i16]) -> f32 {
    if window.is_empty() {
        return 0.0;
    }
    let sum: f32 = window
        .iter()
        .map(|&s| {
            let v = f32::from(s) / 256.0;
            v * v
        })
        .sum();
    ((sum / window.len() as f32).sqrt() / LEVEL_SCALE).min(1.0)
}

/// Each window of the recording with what the cleaned sound says about it.
pub(crate) fn readings(heard: &Heard) -> impl Iterator<Item = (&[i16], Reading)> {
    let mut clean = heard.clean.chunks(LEVEL_WINDOW);
    let mut speech = heard.speech.iter().copied();
    heard.samples.chunks(LEVEL_WINDOW).map(move |window| {
        let reading = Reading {
            level: level(clean.next().unwrap_or(window)),
            speech: speech.next(),
        };
        (window, reading)
    })
}

/// Loudest window of a frame.
pub(crate) fn frame_level(heard: &Heard) -> f32 {
    readings(heard).map(|r| r.1.level).fold(0.0, f32::max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_device_or_a_nap_ends_the_capture() {
        let start = SystemTime::now();
        let mut watch = Watch {
            seen: start,
            quiet: 0,
        };
        let at = |ms| start + Duration::from_millis(ms);
        for n in 1..u64::from(STALL_POLLS) {
            assert_eq!(watch.check(at(n * 200), false), None);
        }
        assert_eq!(watch.check(at(2_900), true), None);
        for n in 0..u64::from(STALL_POLLS) - 1 {
            assert_eq!(watch.check(at(3_000 + n * 200), false), None);
        }
        assert_eq!(
            watch.check(at(6_000), false),
            Some(MicFault::Device(AudioInError::Unavailable))
        );
        assert_eq!(watch.check(at(60_000), true), Some(MicFault::Slept));
    }

    #[test]
    fn loudness_uses_the_desktop_scale() {
        assert_eq!(level(&[0; 256]), 0.0);
        assert_eq!(level(&[i16::MAX; 256]), 1.0);
        // 0.075 is the level Desktop counts as speech.
        assert!((level(&[806; 256]) - 0.075).abs() < 0.001);
    }
}
