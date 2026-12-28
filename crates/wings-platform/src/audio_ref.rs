//! What Wings is playing right now, as the microphone will hear it: the echo canceller's reference.
//!
//! Every output writes the samples it hands to the device into a [`Track`]. While a microphone is
//! in use, [`Reference`] reads them back in step with it. The two devices run on different clocks,
//! deliver in bursts and start and stop on their own, so the reading position follows the time
//! stamps slowly and only jumps when it is far off.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::audio_track::{Sinc, Track};

/// Rate of every output.
pub(crate) const OUT_RATE: u32 = 48_000;
/// Rate of the microphone and of everything done to its signal.
pub(crate) const MIC_RATE: u32 = 16_000;
/// Samples in 10 ms of microphone sound.
pub const FRAME: usize = MIC_RATE as usize / 100;
/// Two seconds, far more than any delay between a write and its echo.
const TRACK: usize = OUT_RATE as usize * 2;
const OUT_FRAME: f64 = OUT_RATE as f64 / 100.0;
const PER_NS: f64 = OUT_RATE as f64 / 1e9;
/// How long after it was written a sample is used. It hides the bursts devices write in, and has
/// to stay below the time sound takes from there to the microphone.
const MARGIN: f64 = 0.020 * OUT_RATE as f64;
/// Beyond this the devices were interrupted, not drifting.
const JUMP: f64 = 0.100 * OUT_RATE as f64;
/// Share of the error made up per frame: slow, so jittery stamps do not wobble the sound.
const PULL: f64 = 0.0005;
/// An output that has not written for this long is closed.
const SILENT_NS: u64 = 150_000_000;

static OUTPUTS: Mutex<Vec<Weak<Track>>> = Mutex::new(Vec::new());
static LISTENERS: AtomicUsize = AtomicUsize::new(0);

/// A track for a new output, read by any microphone in use.
pub(crate) fn new_output() -> Arc<Track> {
    let track = Arc::new(Track::new(TRACK));
    let mut outputs = OUTPUTS.lock().unwrap_or_else(|e| e.into_inner());
    outputs.retain(|t| t.strong_count() > 0);
    outputs.push(Arc::downgrade(&track));
    track
}

/// Whether a microphone needs the reference. Outputs stay open through pauses while it does.
pub(crate) fn wanted() -> bool {
    LISTENERS.load(Ordering::Relaxed) > 0
}

/// One output, read at the pace of the microphone.
#[derive(Debug)]
struct Follow {
    track: Arc<Track>,
    /// Where the next frame starts, once it is known.
    at: Option<f64>,
}

impl Follow {
    /// Adds the 10 ms that belong to a microphone frame ending at `time`. False when silent.
    fn add(&mut self, sinc: &Sinc, time: u64, out: &mut [f32; FRAME]) -> bool {
        let (written, stamp) = self.track.head();
        if written == 0 || time > stamp + SILENT_NS {
            self.at = None;
            return false;
        }
        let since = (time as f64 - stamp as f64) * PER_NS;
        let want = written as f64 + since - MARGIN - OUT_FRAME;
        let at = match self.at {
            Some(at) if (want - at).abs() < JUMP => at,
            _ => want,
        };
        let step = (OUT_FRAME + (want - at) * PULL) / FRAME as f64;
        for (i, out) in out.iter_mut().enumerate() {
            let sample = |n| f32::from(self.track.get(n, written));
            *out += sinc.at(at + i as f64 * step, sample);
        }
        self.at = Some(at + step * FRAME as f64);
        true
    }
}

/// The sum of everything Wings plays. Nothing is kept or computed without one of these.
#[derive(Debug)]
pub struct Reference {
    follows: Vec<Follow>,
    sinc: Sinc,
}

impl Reference {
    pub fn new() -> Self {
        LISTENERS.fetch_add(1, Ordering::Relaxed);
        Self {
            follows: Vec::new(),
            sinc: Sinc::new(OUT_RATE, MIC_RATE),
        }
    }

    /// The 10 ms played before a microphone frame that ended at `time`.
    pub(crate) fn frame(&mut self, time: u64) -> [i16; FRAME] {
        // Only opening an output takes this lock for longer than a glance.
        if let Ok(outputs) = OUTPUTS.try_lock() {
            for track in outputs.iter().filter_map(Weak::upgrade) {
                if !self.follows.iter().any(|f| Arc::ptr_eq(&f.track, &track)) {
                    self.follows.push(Follow { track, at: None });
                }
            }
        }
        let mut sum = [0.0; FRAME];
        for follow in &mut self.follows {
            follow.add(&self.sinc, time, &mut sum);
        }
        self.follows.retain(|f| Arc::strong_count(&f.track) > 1);
        sum.map(|s| s.round().clamp(-32_768.0, 32_767.0) as i16)
    }
}

impl Default for Reference {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Reference {
    fn drop(&mut self) {
        LISTENERS.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    /// A slow rise and fall, so a position can be read off its phase.
    fn wave(n: f64) -> f64 {
        8_000.0 * (std::f64::consts::TAU * 200.0 * n / f64::from(OUT_RATE)).sin()
    }

    /// Plays `seconds` on an output whose clock is off by `ppm` and that writes `burst` samples at
    /// a time, `jitter` ms late at random. Returns the delay of each frame in ms.
    fn delays(seconds: usize, ppm: f64, burst: usize, jitter: u64) -> Vec<f64> {
        let track = Arc::new(Track::new(TRACK));
        let mut follow = Follow {
            track: Arc::clone(&track),
            at: None,
        };
        let sinc = Sinc::new(OUT_RATE, MIC_RATE);
        let rate = f64::from(OUT_RATE) * (1.0 + ppm / 1e6);
        let (mut n, mut seed, mut out) = (0u64, 7u64, Vec::new());
        for frame in 1..=seconds * 100 {
            let time = frame as u64 * 10 * MS;
            while (n + burst as u64) as f64 / rate * 1e9 <= time as f64 {
                let from = n;
                n += burst as u64;
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let late = (seed >> 33) % (jitter * MS + 1);
                let stamp = (n as f64 / rate * 1e9) as u64 + late;
                track.write(
                    (0..burst).map(|i| wave((from + i as u64) as f64) as i16),
                    stamp,
                );
            }
            let mut heard = [0.0; FRAME];
            if !follow.add(&sinc, time, &mut heard) {
                continue;
            }
            let ahead = n as f64 - follow.at.unwrap();
            let played = time as f64 / 1e9 * rate;
            out.push((played - follow.at.unwrap()) / 48.0);
            assert!(
                ahead > -1.0,
                "read {ahead} samples that were not written yet"
            );
            // What was read is the wave at that place, not merely something.
            let first = follow.at.unwrap() - OUT_FRAME;
            if out.len() > 10 {
                let want = wave(first);
                assert!(
                    (f64::from(heard[0]) - want).abs() < 200.0,
                    "{} {want}",
                    heard[0]
                );
            }
        }
        out
    }

    #[test]
    fn the_reference_keeps_its_distance_through_drift_bursts_and_jitter() {
        for (ppm, burst, jitter) in [
            (0.0, 480, 0),
            (0.0, 960, 4),
            (100.0, 960, 4),
            (-300.0, 480, 2),
            (300.0, 960, 6),
        ] {
            let delays = delays(60, ppm, burst, jitter);
            let late = &delays[delays.len() / 2..];
            let (low, high) = late
                .iter()
                .fold((f64::MAX, f64::MIN), |(l, h), &d| (l.min(d), h.max(d)));
            // An echo canceller follows slow changes; it must not see fast ones.
            let fastest = delays
                .windows(2)
                .map(|w| (w[1] - w[0]).abs())
                .fold(0.0, f64::max);
            assert!(high - low < 1.5, "{ppm} ppm: {low}..{high} ms");
            assert!(fastest < 0.02, "{ppm} ppm: {fastest} ms in one frame");
            assert!((5.0..45.0).contains(&low), "{ppm} ppm: {low} ms");
        }
    }

    #[test]
    fn an_output_that_stops_is_silent_and_starts_over() {
        let track = Arc::new(Track::new(TRACK));
        let mut follow = Follow {
            track: Arc::clone(&track),
            at: None,
        };
        let (sinc, mut out) = (Sinc::new(OUT_RATE, MIC_RATE), [0.0; FRAME]);
        assert!(!follow.add(&sinc, 5 * MS, &mut out), "never opened");
        track.write(vec![1_000; 4_800].into_iter(), 100 * MS);
        assert!(follow.add(&sinc, 100 * MS, &mut out));
        assert!((out[80] - 1_000.0).abs() < 20.0);
        out = [0.0; FRAME];
        assert!(!follow.add(&sinc, 400 * MS, &mut out));
        assert_eq!((out[80], follow.at), (0.0, None));
        // It comes back a second later: the old position is meaningless.
        track.write(vec![2_000; 4_800].into_iter(), 1_400 * MS);
        assert!(follow.add(&sinc, 1_400 * MS, &mut out));
        assert!((out[80] - 2_000.0).abs() < 40.0);
    }

    #[test]
    fn outputs_are_summed_and_forgotten_when_closed() {
        let mut reference = Reference::new();
        assert!(wanted());
        let (speech, cue) = (new_output(), new_output());
        let now = crate::audio_track::now_ns();
        speech.write(vec![300; 4_800].into_iter(), now);
        cue.write(vec![40; 4_800].into_iter(), now);
        let both = reference.frame(now)[80];
        assert!((330..=350).contains(&both), "{both}");
        drop(cue);
        reference.frame(now);
        let one = reference.frame(now)[80];
        assert!((290..=310).contains(&one), "{one}");
    }
}
