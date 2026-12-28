//! Soft blips while the agent works during a voice conversation, so the silence does not read as a
//! lost call. Ports Desktop `lib/thinking-sound.ts`; the tone is made here, so nothing ships.

use std::f64::consts::TAU;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::Duration;

use crate::audio_out::{AudioSink, Pcm};

const RATE: u32 = 48_000;
const SECONDS: f64 = 0.16;
const ATTACK: f64 = 0.02;
const PEAK: f64 = 0.08;
const FLOOR: f64 = 0.0001;
/// G4 and E4, in turn.
const PITCHES: [f64; 2] = [392.0, 329.6];
const FIRST: Duration = Duration::from_millis(400);
/// Between blips: 0.8 to 1.2 seconds, never quite even.
const GAPS_MS: [u64; 5] = [980, 840, 1_130, 1_020, 890];

/// One blip: a short sine that falls a little, with a soft start and end.
pub(crate) fn blip(pitch: f64) -> Pcm {
    let count = (SECONDS * f64::from(RATE)) as usize;
    let mut phase = 0.0;
    let samples = (0..count).map(|i| {
        let t = i as f64 / f64::from(RATE);
        phase += TAU * pitch * 0.72f64.powf(t / SECONDS) / f64::from(RATE);
        let gain = if t < ATTACK {
            FLOOR * (PEAK / FLOOR).powf(t / ATTACK)
        } else {
            PEAK * (FLOOR / PEAK).powf((t - ATTACK) / (SECONDS - ATTACK))
        };
        (phase.sin() * gain * 32_767.0) as i16
    });
    Pcm {
        sample_rate: RATE,
        samples: samples.collect(),
    }
}

/// Blips until it is dropped, which silences them at once. It never blocks the caller.
#[derive(Debug)]
pub struct ThinkingSound {
    _alive: Sender<()>,
}

impl ThinkingSound {
    pub fn start() -> Self {
        Self::on(crate::audio_out::platform_sink)
    }

    fn on(sink: impl FnOnce() -> Option<Box<dyn AudioSink>> + Send + 'static) -> Self {
        let (alive, stopped) = channel();
        let _ = std::thread::Builder::new()
            .name("wings-thinking".into())
            .spawn(move || {
                let mut wait = FIRST;
                let mut sink = sink();
                for turn in 0.. {
                    // Dropping the handle disconnects this at once.
                    if stopped.recv_timeout(wait) != Err(RecvTimeoutError::Timeout) {
                        break;
                    }
                    let played = sink.as_mut().map(|s| s.play(blip(PITCHES[turn % 2])));
                    if played != Some(true) {
                        return;
                    }
                    wait = Duration::from_millis(GAPS_MS[turn % GAPS_MS.len()]);
                }
                if let Some(sink) = &mut sink {
                    sink.stop();
                }
            });
        Self { _alive: alive }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<&'static str>>>);

    impl AudioSink for Log {
        fn play(&mut self, _: Pcm) -> bool {
            self.0.lock().unwrap().push("blip");
            true
        }
        fn stop(&mut self) {
            self.0.lock().unwrap().push("stop");
        }
    }

    #[test]
    fn a_blip_is_short_soft_and_starts_and_ends_silent() {
        for pitch in PITCHES {
            let pcm = blip(pitch);
            let peak = pcm.samples.iter().map(|s| s.unsigned_abs()).max().unwrap();
            assert_eq!(pcm.samples.len(), 7_680);
            assert!((2_000..=2_621).contains(&peak), "{peak}");
            let ends = [&pcm.samples[..40], &pcm.samples[7_640..]].concat();
            assert!(ends.iter().all(|s| s.abs() < 12), "a click");
        }
        assert!(GAPS_MS.iter().all(|ms| (800..=1_200).contains(ms)));
    }

    #[test]
    fn blips_wait_a_moment_repeat_and_stop_at_once() {
        let log = Log::default();
        let sink = log.clone();
        let started = Instant::now();
        let sound = ThinkingSound::on(move || Some(Box::new(sink)));
        let count = |n| {
            while log.0.lock().unwrap().len() < n {
                assert!(started.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        count(1);
        assert!(started.elapsed() >= FIRST);
        count(2);
        let dropped = Instant::now();
        drop(sound);
        count(3);
        assert!(dropped.elapsed() < Duration::from_millis(300));
        assert_eq!(*log.0.lock().unwrap(), ["blip", "blip", "stop"]);
        // A quick answer never lets it start.
        let log = Log::default();
        let sink = log.clone();
        drop(ThinkingSound::on(move || Some(Box::new(sink))));
        std::thread::sleep(FIRST + Duration::from_millis(100));
        assert_eq!(*log.0.lock().unwrap(), ["stop"]);
    }
}
