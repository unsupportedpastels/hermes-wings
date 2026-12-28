//! A stretch of recent sound shared between an audio callback and a worker, without locks.
//!
//! The writer never waits, allocates or fails: old samples are overwritten. Each write is stamped,
//! so a reader can tell when a sample passed, which is what ties two devices with different clocks
//! together.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicI16, AtomicU64, Ordering};
use std::time::Instant;

/// Nanoseconds since the first call in this process.
pub(crate) fn now_ns() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// The most recent samples of one stream, addressed by their number since it began.
#[derive(Debug)]
pub(crate) struct Track {
    slots: Box<[AtomicI16]>,
    written: AtomicU64,
    stamp: AtomicU64,
}

impl Track {
    pub(crate) fn new(samples: usize) -> Self {
        // The clock starts here, not in a callback.
        let stamp = AtomicU64::new(now_ns());
        Self {
            slots: (0..samples.max(1)).map(|_| AtomicI16::new(0)).collect(),
            written: AtomicU64::new(0),
            stamp,
        }
    }

    pub(crate) const fn len(&self) -> usize {
        self.slots.len()
    }

    /// Appends samples that end at `now`. One writer at a time.
    pub(crate) fn write(&self, samples: impl ExactSizeIterator<Item = i16>, now: u64) {
        let (mut at, count) = (self.written.load(Ordering::Relaxed), samples.len() as u64);
        for sample in samples {
            self.slots[(at % self.slots.len() as u64) as usize].store(sample, Ordering::Relaxed);
            at += 1;
        }
        if count > 0 {
            self.stamp.store(now, Ordering::Relaxed);
            self.written.store(at, Ordering::Release);
        }
    }

    /// How many samples were written, and when the last one was.
    pub(crate) fn head(&self) -> (u64, u64) {
        let written = self.written.load(Ordering::Acquire);
        (written, self.stamp.load(Ordering::Relaxed))
    }

    /// Sample number `at`, or silence when it is not there yet or no longer.
    pub(crate) fn get(&self, at: i64, written: u64) -> i16 {
        let kept = written.saturating_sub(self.slots.len() as u64);
        match u64::try_from(at) {
            Ok(at) if at >= kept && at < written => {
                self.slots[(at % self.slots.len() as u64) as usize].load(Ordering::Relaxed)
            }
            _ => 0,
        }
    }
}

/// Windowed-sinc interpolation, for sample rates that do not divide and clocks that do not agree.
#[derive(Debug)]
pub(crate) struct Sinc {
    /// `STEPS + 1` rows of `2 * half` weights, one row per fraction of a sample.
    weights: Vec<f32>,
    half: usize,
}

const STEPS: usize = 64;

impl Sinc {
    /// Keeps what fits below half of both rates.
    pub(crate) fn new(from: u32, to: u32) -> Self {
        let cutoff = (f64::from(to) / f64::from(from)).min(1.0) * 0.92;
        let half = (12.0 / cutoff).ceil() as usize;
        let mut weights = Vec::with_capacity((STEPS + 1) * 2 * half);
        for step in 0..=STEPS {
            let fraction = step as f64 / STEPS as f64;
            let row = weights.len();
            for tap in 0..2 * half {
                let x = tap as f64 - (half as f64 - 1.0) - fraction;
                let angle = std::f64::consts::PI * x * cutoff;
                let sinc = if x.abs() < 1e-9 {
                    1.0
                } else {
                    angle.sin() / angle
                };
                let edge = (x / half as f64).clamp(-1.0, 1.0);
                let window = 0.5 + 0.5 * (std::f64::consts::PI * edge).cos();
                weights.push((sinc * window) as f32);
            }
            let sum: f32 = weights[row..].iter().sum();
            weights[row..].iter_mut().for_each(|w| *w /= sum);
        }
        Self { weights, half }
    }

    /// Samples needed on either side of a position.
    pub(crate) const fn reach(&self) -> usize {
        self.half
    }

    /// The value at `at`, where `sample` returns the sample with a given number.
    pub(crate) fn at(&self, at: f64, sample: impl Fn(i64) -> f32) -> f32 {
        let whole = at.floor();
        let row = (at - whole) * STEPS as f64;
        let (low, blend) = (row as usize, (row - row.floor()) as f32);
        let width = 2 * self.half;
        let first = whole as i64 - (self.half as i64 - 1);
        // There is one row more than there are steps.
        let (a, b) = self.weights[low * width..][..2 * width].split_at(width);
        let weights = a.iter().zip(b).map(|(a, b)| a + (b - a) * blend);
        let sound = (first..).map(sample);
        weights
            .zip(sound)
            .map(|(weight, sample)| weight * sample)
            .sum()
    }
}

/// Converts a stream to another sample rate, without seams between its pieces.
#[derive(Debug)]
pub(crate) struct Resampler {
    from: u32,
    to: u32,
    sinc: Sinc,
    kept: Vec<i16>,
    at: f64,
}

impl Resampler {
    pub(crate) fn new(from: u32, to: u32) -> Self {
        let sinc = Sinc::new(from, to);
        let lead = sinc.reach();
        Self {
            from,
            to,
            kept: vec![0; lead],
            at: lead as f64,
            sinc,
        }
    }

    pub(crate) const fn from(&self) -> u32 {
        self.from
    }

    pub(crate) fn push(&mut self, samples: &[i16]) -> Vec<i16> {
        if self.from == self.to {
            return samples.to_vec();
        }
        self.kept.extend_from_slice(samples);
        let (step, reach) = (f64::from(self.from) / f64::from(self.to), self.sinc.reach());
        let mut out = Vec::with_capacity((samples.len() as f64 / step) as usize + 1);
        while self.at as usize + reach < self.kept.len() {
            let value = self.sinc.at(self.at, |i| f32::from(self.kept[i as usize]));
            out.push(value.round().clamp(-32_768.0, 32_767.0) as i16);
            self.at += step;
        }
        let done = (self.at as usize).saturating_sub(reach);
        self.kept.drain(..done);
        self.at -= done as f64;
        out
    }

    /// The end of the sound, which `push` holds back for its neighbors.
    pub(crate) fn finish(&mut self) -> Vec<i16> {
        let rest = self.push(&vec![0; self.sinc.reach()]);
        *self = Self::new(self.from, self.to);
        rest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, hertz: f64, samples: usize) -> Vec<i16> {
        let step = std::f64::consts::TAU * hertz / f64::from(rate);
        let wave = |i| (10_000.0 * (step * i as f64).sin()) as i16;
        (0..samples).map(wave).collect()
    }

    fn power(samples: &[i16]) -> f64 {
        let sum: f64 = samples.iter().map(|&s| f64::from(s).powi(2)).sum();
        sum / samples.len() as f64
    }

    #[test]
    fn a_track_keeps_the_newest_samples_and_reads_silence_elsewhere() {
        let track = Track::new(4);
        track.write([1, 2, 3].into_iter(), 10);
        assert_eq!(track.head(), (3, 10));
        assert_eq!([-1, 0, 2, 3].map(|i| track.get(i, 3)), [0, 1, 3, 0]);
        track.write([4, 5, 6].into_iter(), 20);
        assert_eq!([1, 2, 5, 6].map(|i| track.get(i, 6)), [0, 3, 6, 0]);
        track.write([].into_iter(), 30);
        assert_eq!(track.head(), (6, 20));
    }

    #[test]
    fn resampling_keeps_the_tone_and_has_no_seams() {
        for (from, to) in [
            (24_000, 48_000),
            (22_050, 48_000),
            (44_100, 48_000),
            (48_000, 16_000),
        ] {
            let source = tone(from, 440.0, from as usize / 2);
            let whole = Resampler::new(from, to).push(&source);
            let mut pieces = Resampler::new(from, to);
            let joined: Vec<i16> = source.chunks(333).flat_map(|p| pieces.push(p)).collect();
            // The position is kept in fractions, so a last digit may round the other way.
            assert_eq!(whole.len(), joined.len(), "{from}");
            let same = |(a, b): (&i16, &i16)| a.abs_diff(*b) <= 1;
            assert!(whole.iter().zip(&joined).all(same), "{from}: a seam");
            let want = tone(to, 440.0, whole.len());
            let quarter = whole.len() / 4;
            let worst = (quarter..3 * quarter)
                .map(|i| (i32::from(whole[i]) - i32::from(want[i])).abs())
                .max();
            assert!(worst < Some(120), "{from} to {to}: {worst:?}");
            let total = whole.len() + pieces.finish().len();
            assert!(
                total.abs_diff(to as usize / 2) <= 2,
                "{from} to {to}: {total}"
            );
        }
        // Too high for the new rate: it must vanish, not fold back into the voice.
        let hiss = Resampler::new(48_000, 16_000).push(&tone(48_000, 11_000.0, 24_000));
        assert!(power(&hiss[500..7_000]) < power(&tone(48_000, 11_000.0, 24_000)) / 1e4);
    }
}
