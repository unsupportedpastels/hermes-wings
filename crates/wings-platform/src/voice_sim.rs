//! A room for tests: two generated voices, a loudspeaker, walls and noise. Shared with the tests
//! of the conversation in `wings-app`, which include this file by path.

use std::f32::consts::TAU;

pub const RATE: usize = 16_000;

/// The user, a woman's voice: "Wait, stop for a second. What about the tests on Windows?"
pub const USER: &[u8] = include_bytes!("voice_samples/near.ulaw");
/// Hermes, a man's voice, reading two sentences about a build.
pub const HERMES: &[u8] = include_bytes!("voice_samples/far.ulaw");

/// Decodes one of the voices, at 16 kHz, `gain` dB louder than -26 dBFS.
pub fn voice(clip: &[u8], gain: f32) -> Vec<i16> {
    let samples: Vec<f32> = clip
        .iter()
        .map(|&byte| {
            let byte = !byte;
            let size = ((i32::from(byte & 0x0F) << 3) + 0x84) << ((byte >> 4) & 7);
            let size = (size - 0x84) as f32;
            if byte & 0x80 == 0 { size } else { -size }
        })
        .collect();
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
    let scale = 32_768.0 * db(-26.0 + gain) / rms;
    samples.iter().map(|s| (s * scale) as i16).collect()
}

/// The amplitude ratio of `value` dB.
pub fn db(value: f32) -> f32 {
    10f32.powf(value / 20.0)
}

pub fn power(samples: &[i16]) -> f64 {
    let sum: f64 = samples.iter().map(|&s| f64::from(s).powi(2)).sum();
    sum / samples.len().max(1) as f64
}

/// How much louder `a` is than `b`, in dB.
pub fn louder(a: f64, b: f64) -> f64 {
    10.0 * ((a + 1e-3) / (b + 1e-3)).log10()
}

/// Repeats `clip` with half a second between, for `seconds`.
pub fn looped(clip: &[i16], seconds: usize) -> Vec<i16> {
    let pause = std::iter::repeat_n(0, RATE / 2);
    let round: Vec<i16> = clip.iter().copied().chain(pause).collect();
    round.iter().copied().cycle().take(seconds * RATE).collect()
}

pub fn random(seed: &mut u64) -> f32 {
    *seed = seed
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    (*seed >> 40) as f32 / (1u64 << 23) as f32 - 1.0
}

/// A fan: low-heavy noise at `level` dBFS.
pub fn noise(samples: usize, level: f32) -> Vec<f32> {
    let (mut seed, mut low) = (11, 0.0f32);
    let raw: Vec<f32> = (0..samples)
        .map(|_| {
            low = 0.95 * low + 0.05 * random(&mut seed);
            low + 0.02 * random(&mut seed)
        })
        .collect();
    let rms = (raw.iter().map(|s| s * s).sum::<f32>() / samples as f32).sqrt();
    let scale = 32_768.0 * db(level) / rms;
    raw.iter().map(|s| s * scale).collect()
}

/// The way from the loudspeaker to the microphone.
#[derive(Clone, Copy, Debug)]
pub struct Room {
    pub delay_ms: usize,
    /// Echo at the microphone compared with the played signal, in dB.
    pub gain: f32,
    /// Time for the sound to die away by 60 dB, in ms.
    pub reverb_ms: usize,
    /// How hard the loudspeaker is driven. 0 is perfectly clean.
    pub drive: f32,
}

impl Room {
    pub const LAPTOP: Self = Self {
        delay_ms: 60,
        gain: -6.0,
        reverb_ms: 200,
        drive: 0.4,
    };
    pub const DESK: Self = Self {
        delay_ms: 110,
        gain: 0.0,
        reverb_ms: 450,
        drive: 0.2,
    };

    pub fn echo(&self, played: &[i16]) -> Vec<f32> {
        // The loudspeaker: no deep bass, little treble, squashed peaks.
        let (low, high) = (TAU * 180.0 / RATE as f32, TAU * 5_500.0 / RATE as f32);
        let (mut bass, mut treble) = (0.0f32, 0.0f32);
        let direct: Vec<f32> = played
            .iter()
            .map(|&s| {
                let mut x = f32::from(s) / 32_768.0;
                bass += low.min(1.0) * (x - bass);
                x -= bass;
                treble += high.min(0.9) * (x - treble);
                let drive = 1.0 + 8.0 * self.drive;
                if self.drive > 0.0 {
                    (treble * drive).tanh() / drive
                } else {
                    treble
                }
            })
            .collect();
        let at = |i: usize, back: usize| i.checked_sub(back).map_or(0.0, |i| direct[i]);
        let delay = self.delay_ms * RATE / 1_000;
        let walls = [
            (0, 1.0),
            (37, -0.45),
            (91, 0.38),
            (153, 0.3),
            (241, -0.26),
            (389, 0.2),
        ];
        let mut combs = [1_117, 1_327, 1_481, 1_559].map(|len| {
            let decay = 0.001f32.powf(len as f32 / (self.reverb_ms * RATE / 1_000) as f32);
            (vec![0.0f32; len], decay)
        });
        let mut out: Vec<f32> = (0..played.len())
            .map(|i| {
                let early: f32 = walls.iter().map(|w| w.1 * at(i, delay + w.0)).sum();
                let tail: f32 = combs
                    .iter_mut()
                    .map(|(line, decay)| {
                        let slot = i % line.len();
                        let old = line[slot];
                        line[slot] = at(i, delay + 300) + old * *decay;
                        old
                    })
                    .sum();
                early + 0.06 * tail
            })
            .collect();
        let rms = |x: &mut dyn Iterator<Item = f32>| x.map(|s| s * s).sum::<f32>().sqrt();
        let scale = rms(&mut played.iter().map(|&s| f32::from(s)))
            / rms(&mut out.iter().copied()).max(1e-9);
        out.iter_mut().for_each(|s| *s *= scale * db(self.gain));
        out
    }
}

/// What the microphone picks up: all of `sounds` together.
pub fn microphone(sounds: &[&[f32]]) -> Vec<i16> {
    let len = sounds.iter().map(|s| s.len()).max().unwrap_or(0);
    let sum = |i: usize| sounds.iter().filter_map(|s| s.get(i)).sum::<f32>();
    (0..len)
        .map(|i| sum(i).clamp(-32_768.0, 32_767.0) as i16)
        .collect()
}

/// `clip` starting at `at` seconds.
pub fn starting_at(clip: &[i16], at: f32) -> Vec<f32> {
    let pause = std::iter::repeat_n(0.0, (at * RATE as f32) as usize);
    pause.chain(clip.iter().map(|&s| f32::from(s))).collect()
}
