//! Turn-end completion sound (Hermes Desktop `lib/completion-sound.ts` + `store/completion-sound.ts`).
//!
//! Hermes Desktop builds each cue from WebAudio oscillators, noise bursts and envelopes. Wings
//! renders the same graph to PCM sample by sample and hands it to [`crate::audio_out`]:
//! voices → master gain (`volume/100 × 0.96`) → low-pass 3800 Hz (Q 0.32 dB) → dry 0.88 +
//! reverb send 0.34 (1.6 s decaying-noise impulse, convolver-normalised).
//!
//! Where Hermes Desktop reaches for `Math.random()` (noise bursts, the reverb impulse) Wings uses
//! a fixed-seed generator, so the same cue renders the same PCM every time.
//!
//! Playback rule (Hermes Desktop `playCompletionSound`, called on every `message.complete` that
//! carries a session id): nothing when sounds are muted, the variant is "None" or the volume is 0;
//! otherwise one cue per session per second across windows (`createAmbientClaimArbiter`, 1000 ms).
//! There is no focus condition. Preview ignores the mute (`previewCompletionSound`).

mod presets;
#[cfg(test)]
mod tests;
mod worker;

pub use presets::preset;

use crate::audio_out::{AudioSink, Pcm};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::f64::consts::PI;
use std::time::{Duration, Instant};
use worker::{PcmCache, SoundWorker};

pub const SAMPLE_RATE: u32 = 48_000;
/// Upper bound accepted by [`render_voices`] so extreme sample rates cannot OOM or stall.
const MAX_SAMPLE_RATE: u32 = 384_000;
/// Hermes Desktop schedules every cue at `ac.currentTime + 0.01`.
const LEAD: f64 = 0.01;
/// Every oscillator / noise source stops 20 ms after its envelope reaches the floor.
const TAIL: f64 = 0.02;
const FLOOR: f64 = 0.0001;
const REVERB_SECONDS: f64 = 1.6;
/// Variant id constants from Hermes Desktop `store/completion-sound.ts`.
pub const NO_SOUND: u8 = 0;
pub const VARIANT_COUNT: u8 = 14;
pub const DEFAULT_VARIANT: u8 = 1;
pub const DEFAULT_VOLUME: u8 = 50;
/// Maximum number of rendered `(variant, volume)` cues retained in memory.
pub const MAX_CACHE_ENTRIES: usize = 16;
/// Maximum distinct session-claim entries retained within a single [`CLAIM_INTERVAL`].
const MAX_CLAIMS: usize = 256;
/// Hermes Desktop `DEDUPE_INTERVAL_MS`.
const CLAIM_INTERVAL: Duration = Duration::from_millis(1000);

pub(super) fn real_audio_denied() -> bool {
    crate::real_web_view_denied() || crate::audio_in::real_audio_in_denied()
}

/// Completion-sound preferences supplied by the host settings store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoundPrefs {
    pub mute_sounds: bool,
    pub sound_variant: u8,
    pub sound_volume: u8,
}

impl Default for SoundPrefs {
    fn default() -> Self {
        Self {
            mute_sounds: false,
            sound_variant: DEFAULT_VARIANT,
            sound_volume: DEFAULT_VOLUME,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Osc {
    Sine,
    Square,
    Triangle,
}

/// One scheduled voice; `start` is seconds after the cue's t0.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Voice {
    /// `voice()`: one enveloped oscillator.
    Tone {
        start: f64,
        freq: f64,
        dur: f64,
        gain: f64,
        attack: f64,
        osc: Osc,
    },
    /// `pluckVoice()`: triangle strike gliding from `from` to `to`.
    Pluck {
        start: f64,
        from: f64,
        to: f64,
        gain: f64,
        decay: f64,
        glide: f64,
        attack: f64,
    },
    /// `bloomVoice()`: slow swell, hold, decay.
    Bloom {
        start: f64,
        freq: f64,
        freq_to: Option<f64>,
        gain: f64,
        attack: f64,
        hold: f64,
        decay: f64,
        detune: f64,
    },
    /// `airPuff()`: 0.12 s of band-passed noise.
    Air {
        start: f64,
        freq: f64,
        gain: f64,
        decay: f64,
        q: f64,
    },
    /// `whooshVoice()`: 0.4 s of noise through a sweeping band-pass.
    Whoosh {
        start: f64,
        from: f64,
        to: f64,
        gain: f64,
        decay: f64,
        q: f64,
    },
    /// `sweepVoice()`: oscillator pitch sweep.
    Sweep {
        start: f64,
        from: f64,
        to: f64,
        gain: f64,
        decay: f64,
        attack: f64,
        osc: Osc,
    },
}

/// `resolveCompletionSoundVariantId`: 0..=14, anything else is the default.
pub fn resolve_variant(id: i64) -> u8 {
    if (0..=VARIANT_COUNT as i64).contains(&id) {
        id as u8
    } else {
        DEFAULT_VARIANT
    }
}

/// `resolveCompletionSoundVolume`: clamp to 0..=100.
pub fn resolve_volume(v: i64) -> u8 {
    v.clamp(0, 100) as u8
}

/// `completionSoundMasterGain`: 50 % = 0.48, 100 % = 0.96.
pub fn master_gain(volume: u8) -> f64 {
    resolve_volume(volume as i64) as f64 / 100. * 0.96
}

/// WebAudio `exponentialRampToValueAtTime` from `v0` at 0 to `v1` at `len`.
fn exp_ramp(v0: f64, v1: f64, t: f64, len: f64) -> f64 {
    if len <= 0. {
        v1
    } else {
        v0 * (v1 / v0).powf((t / len).clamp(0., 1.))
    }
}

impl Voice {
    fn start(&self) -> f64 {
        match *self {
            Voice::Tone { start, .. }
            | Voice::Pluck { start, .. }
            | Voice::Bloom { start, .. }
            | Voice::Air { start, .. }
            | Voice::Whoosh { start, .. }
            | Voice::Sweep { start, .. } => start,
        }
    }

    /// When the envelope reaches the floor, relative to `start`.
    fn env_end(&self) -> f64 {
        match *self {
            Voice::Tone { dur, .. } => dur,
            Voice::Pluck { decay, .. } | Voice::Air { decay, .. } | Voice::Whoosh { decay, .. } => {
                decay
            }
            Voice::Sweep { decay, .. } => decay,
            Voice::Bloom {
                attack,
                hold,
                decay,
                ..
            } => attack + hold + decay,
        }
    }

    /// When the source stops sounding, relative to `start`: `osc.stop(end + 0.02)`, or the end
    /// of a noise buffer.
    fn stop(&self) -> f64 {
        let stop = self.env_end() + TAIL;
        match self {
            Voice::Air { .. } => stop.min(0.12),
            Voice::Whoosh { .. } => stop.min(0.4),
            _ => stop,
        }
    }

    fn gain_at(&self, t: f64) -> f64 {
        let (peak, attack, hold, end) = match *self {
            Voice::Tone {
                gain, attack, dur, ..
            } => (gain, attack, 0., dur),
            Voice::Pluck {
                gain,
                attack,
                decay,
                ..
            } => (gain, attack, 0., decay),
            Voice::Sweep {
                gain,
                attack,
                decay,
                ..
            } => (gain, attack, 0., decay),
            Voice::Air { gain, decay, .. } => (gain, 0.018, 0., decay),
            Voice::Whoosh { gain, decay, .. } => (gain, 0.03, 0., decay),
            Voice::Bloom {
                gain,
                attack,
                hold,
                decay,
                ..
            } => (gain, attack, hold, attack + hold + decay),
        };
        let peak = peak.max(0.0002);
        if t < attack {
            exp_ramp(FLOOR, peak, t, attack)
        } else if t < attack + hold {
            peak
        } else if t < end {
            exp_ramp(peak, FLOOR, t - attack - hold, end - attack - hold)
        } else {
            FLOOR
        }
    }

    fn freq_at(&self, t: f64) -> f64 {
        match *self {
            Voice::Tone { freq, .. } | Voice::Air { freq, .. } => freq,
            Voice::Pluck {
                from, to, glide, ..
            } => exp_ramp(from, to, t, glide),
            Voice::Sweep {
                from, to, decay, ..
            } => exp_ramp(from, to, t, decay - 0.02),
            Voice::Whoosh {
                from, to, decay, ..
            } => exp_ramp(from, to, t, decay),
            Voice::Bloom {
                freq,
                freq_to,
                attack,
                hold,
                detune,
                ..
            } => {
                let f = match freq_to {
                    Some(to) => exp_ramp(freq, to, t, attack + hold * 0.6),
                    None => freq,
                };
                f * 2f64.powf(detune / 1200.)
            }
        }
    }

    fn osc(&self) -> Option<Osc> {
        match *self {
            Voice::Tone { osc, .. } | Voice::Sweep { osc, .. } => Some(osc),
            Voice::Pluck { .. } => Some(Osc::Triangle),
            Voice::Bloom { .. } => Some(Osc::Sine),
            Voice::Air { .. } | Voice::Whoosh { .. } => None,
        }
    }
}

/// Peak of the full-band square wave (Wilbraham–Gibbs); WebAudio normalises built-in periodic
/// waves to a peak of 1.
const SQUARE_NORM: f64 = 1.178_979_744_472_167;

/// One sample of a band-limited oscillator at `phase` (cycles), like WebAudio's built-in waves.
fn osc_sample(osc: Osc, phase: f64, freq: f64, rate: f64) -> f64 {
    if !freq.is_finite() || freq <= 0. || !rate.is_finite() || rate <= 0. {
        return 0.;
    }
    let theta = 2. * PI * phase;
    match osc {
        Osc::Sine => theta.sin(),
        Osc::Square | Osc::Triangle => {
            let mut acc = 0.;
            let mut n = 1u32;
            while n as f64 * freq < rate / 2. {
                let nf = n as f64;
                acc += match osc {
                    Osc::Square => 4. / (nf * PI) * (nf * theta).sin(),
                    _ => {
                        let sign = if (n / 2).is_multiple_of(2) { 1. } else { -1. };
                        sign * 8. / (nf * nf * PI * PI) * (nf * theta).sin()
                    }
                };
                let Some(next) = n.checked_add(2) else {
                    break;
                };
                n = next;
            }
            if osc == Osc::Square {
                acc / SQUARE_NORM
            } else {
                acc
            }
        }
    }
}

/// Deterministic noise in [-1, 1) (xorshift64*), standing in for `Math.random() * 2 - 1`.
struct Noise(u64);

impl Noise {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let v = self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 11;
        v as f64 / (1u64 << 53) as f64 * 2. - 1.
    }
}

/// RBJ biquad, as WebAudio's `BiquadFilterNode` computes it.
#[derive(Default)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    x: [f64; 2],
    y: [f64; 2],
}

impl Biquad {
    /// Low-pass; WebAudio reads a low-pass Q in dB.
    fn lowpass(&mut self, freq: f64, q_db: f64, rate: f64) {
        let w0 = 2. * PI * freq / rate;
        let alpha = w0.sin() / (2. * 10f64.powf(q_db / 20.));
        let c = w0.cos();
        let a0 = 1. + alpha;
        self.b = [(1. - c) / 2. / a0, (1. - c) / a0, (1. - c) / 2. / a0];
        self.a = [-2. * c / a0, (1. - alpha) / a0];
    }

    /// Band-pass with 0 dB peak; Q is linear.
    fn bandpass(&mut self, freq: f64, q: f64, rate: f64) {
        if !freq.is_finite() || !q.is_finite() || q <= 0. || !rate.is_finite() || rate <= 0. {
            self.b = [0.; 3];
            self.a = [0.; 2];
            return;
        }
        let freq = freq.clamp(0., rate * 0.499);
        let w0 = 2. * PI * freq / rate;
        let alpha = w0.sin() / (2. * q);
        let a0 = 1. + alpha;
        self.b = [alpha / a0, 0., -alpha / a0];
        self.a = [-2. * w0.cos() / a0, (1. - alpha) / a0];
    }

    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.b[1] * self.x[0] + self.b[2] * self.x[1]
            - self.a[0] * self.y[0]
            - self.a[1] * self.y[1];
        self.x = [x, self.x[0]];
        self.y = [y, self.y[0]];
        y
    }
}

/// Seconds the voices of `id` sound for after t0 (the last source's stop).
pub fn voices_seconds(id: u8) -> f64 {
    preset(id)
        .iter()
        .map(|v| v.start() + v.stop())
        .fold(0., f64::max)
}

/// The voices of `id` summed through the master gain, before the low-pass and room: the raw
/// mix Hermes Desktop feeds `master`. Includes the 10 ms lead.
pub fn render_voices(id: u8, volume: u8, rate: u32) -> Vec<f64> {
    if rate == 0 {
        return Vec::new();
    }
    let r = rate.min(MAX_SAMPLE_RATE) as f64;
    let len = ((LEAD + voices_seconds(id)) * r).ceil() as usize;
    let mut out = vec![0f64; len];
    let gain = master_gain(volume);
    for (k, v) in preset(id).iter().enumerate() {
        let begin = ((LEAD + v.start()) * r).round() as usize;
        let n = (v.stop() * r).round() as usize;
        let mut phase = 0.;
        let mut noise = Noise(0x9e37_79b9_7f4a_7c15 ^ ((k as u64 + 1) * 0x1000_0001));
        let mut bp = Biquad::default();
        for i in 0..n {
            let Some(slot) = out.get_mut(begin + i) else {
                break;
            };
            let t = i as f64 / r;
            let f = v.freq_at(t);
            let s = match (v.osc(), v) {
                (Some(osc), _) => {
                    let s = osc_sample(osc, phase, f, r);
                    phase = (phase + f / r).fract();
                    s
                }
                (None, Voice::Air { q, .. }) | (None, Voice::Whoosh { q, .. }) => {
                    bp.bandpass(f, *q, r);
                    bp.run(noise.next())
                }
                _ => 0.,
            };
            *slot += s * v.gain_at(t) * gain;
        }
    }
    out
}

/// The 1.6 s room impulse (`makeReverb`, channel 0) and the convolver's normalisation scale.
fn reverb_impulse(rate: u32) -> (Vec<f64>, f64) {
    let len = (rate as f64 * REVERB_SECONDS).floor() as usize;
    let mut noise = Noise(0x005e_ed0f_7e7e_b00b);
    let ir: Vec<f64> = (0..len)
        .map(|i| noise.next() * (1. - i as f64 / len as f64).powf(2.6))
        .collect();
    // WebAudio `ConvolverNode.normalize` (on by default): scale by 1/RMS, calibrated to −58 dB
    // at 44.1 kHz.
    let power = (ir.iter().map(|x| x * x).sum::<f64>() / len as f64)
        .sqrt()
        .max(0.000125);
    let scale = 1. / power * 10f64.powf(-58. * 0.05) * 44_100. / rate as f64;
    (ir, scale)
}

/// In-place radix-2 FFT (`inverse` = unscaled inverse).
fn fft(re: &mut [f64], im: &mut [f64], inverse: bool) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = 2. * PI / len as f64 * if inverse { 1. } else { -1. };
        let (wr, wi) = (ang.cos(), ang.sin());
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1., 0.);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let (xr, xi) = (re[b] * cr - im[b] * ci, re[b] * ci + im[b] * cr);
                re[b] = re[a] - xr;
                im[b] = im[a] - xi;
                re[a] += xr;
                im[a] += xi;
                (cr, ci) = (cr * wr - ci * wi, cr * wi + ci * wr);
            }
        }
        len <<= 1;
    }
}

fn convolve(x: &[f64], h: &[f64]) -> Vec<f64> {
    let out_len = x.len() + h.len() - 1;
    let n = out_len.next_power_of_two();
    let (mut ar, mut ai) = (vec![0.; n], vec![0.; n]);
    let (mut br, mut bi) = (vec![0.; n], vec![0.; n]);
    ar[..x.len()].copy_from_slice(x);
    br[..h.len()].copy_from_slice(h);
    fft(&mut ar, &mut ai, false);
    fft(&mut br, &mut bi, false);
    for i in 0..n {
        let (r, im) = (ar[i] * br[i] - ai[i] * bi[i], ar[i] * bi[i] + ai[i] * br[i]);
        ar[i] = r;
        ai[i] = im;
    }
    fft(&mut ar, &mut ai, true);
    ar.truncate(out_len);
    ar.iter_mut().for_each(|v| *v /= n as f64);
    ar
}

/// The whole cue as Hermes Desktop's `playVariant` routes it, as mono int16 PCM. None for "None"
/// or a silent volume (Hermes Desktop bails before scheduling anything).
pub fn render(id: u8, volume: u8) -> Option<Pcm> {
    if id == NO_SOUND || master_gain(volume) <= 0. || preset(id).is_empty() {
        return None;
    }
    let rate = SAMPLE_RATE;
    let mut lp = Biquad::default();
    lp.lowpass(3800., 0.32, rate as f64);
    let toned: Vec<f64> = render_voices(id, volume, rate)
        .into_iter()
        .map(|s| lp.run(s))
        .collect();
    let (ir, scale) = reverb_impulse(rate);
    let wet = convolve(&toned, &ir);
    let samples = wet
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let dry = toned.get(i).copied().unwrap_or(0.);
            let v = 0.88 * dry + 0.34 * scale * w;
            (v.clamp(-1., 1.) * i16::MAX as f64).round() as i16
        })
        .collect();
    Some(Pcm {
        sample_rate: rate,
        samples,
    })
}

/// The session a gateway event finishes a turn for: Hermes Desktop plays the cue on every
/// `message.complete` that names a session.
pub fn finished_session(params: &serde_json::Value) -> Option<&str> {
    (params["type"] == "message.complete")
        .then(|| params["session_id"].as_str())
        .flatten()
        .filter(|s| !s.is_empty())
}

enum Backend {
    Sync(Option<Box<dyn AudioSink>>),
    Worker(SoundWorker),
}

/// The app-wide completion-sound player: the saved sound prefs, the audio sink, and the
/// one-cue-per-session claim window.
pub struct Sounds {
    muted: bool,
    variant: u8,
    volume: u8,
    backend: Backend,
    claims: HashMap<String, Instant>,
    /// Rendered cues by `(variant, volume)` for synchronous sinks, capped at [`MAX_CACHE_ENTRIES`].
    rendered: PcmCache,
}

impl Default for Sounds {
    fn default() -> Self {
        Self::new(&SoundPrefs::default())
    }
}

impl Sounds {
    fn from_backend(backend: Backend) -> Self {
        Self {
            muted: false,
            variant: DEFAULT_VARIANT,
            volume: DEFAULT_VOLUME,
            backend,
            claims: HashMap::new(),
            rendered: PcmCache::default(),
        }
    }

    /// Construct a player backed by the platform audio sink on a dedicated worker thread
    /// (or an inert sink under `cfg(test)` or [`crate::real_web_view_denied`]).
    pub fn new(prefs: &SoundPrefs) -> Self {
        #[cfg(test)]
        let mut s = Self::with_sink(Some(Box::new(crate::audio_out::RecordingSink::default())));
        #[cfg(not(test))]
        let mut s = if real_audio_denied() || !crate::audio_out::available() {
            Self::with_sink(None)
        } else {
            Self::from_backend(Backend::Worker(SoundWorker::new(|| {
                if real_audio_denied() {
                    None
                } else {
                    crate::audio_out::platform_sink()
                }
            })))
        };
        s.apply(prefs);
        s
    }

    /// Construct a player backed by an explicit synchronous [`AudioSink`].
    pub fn with_sink(sink: Option<Box<dyn AudioSink>>) -> Self {
        Self::from_backend(Backend::Sync(sink))
    }

    #[cfg(test)]
    fn with_worker(factory: impl FnOnce() -> Option<Box<dyn AudioSink>> + Send + 'static) -> Self {
        Self::from_backend(Backend::Worker(SoundWorker::new(factory)))
    }

    #[cfg(test)]
    fn cached_len(&self) -> usize {
        self.rendered.len()
    }

    /// Whether the user turned automatic sounds off.
    pub const fn is_muted(&self) -> bool {
        self.muted
    }

    /// Adopt updated sound preferences.
    pub fn apply(&mut self, prefs: &SoundPrefs) {
        self.muted = prefs.mute_sounds;
        self.variant = resolve_variant(prefs.sound_variant as i64);
        self.volume = resolve_volume(prefs.sound_volume as i64);
    }

    /// The sound preferences in use.
    pub const fn prefs(&self) -> SoundPrefs {
        SoundPrefs {
            mute_sounds: self.muted,
            sound_variant: self.variant,
            sound_volume: self.volume,
        }
    }

    fn dispatch(&mut self, id: u8, interrupt: bool) -> bool {
        if id == NO_SOUND || master_gain(self.volume) <= 0. || preset(id).is_empty() {
            return false;
        }
        let volume = self.volume;
        match &mut self.backend {
            Backend::Sync(sink) => {
                let Some(sink) = sink.as_mut() else {
                    return false;
                };
                if interrupt {
                    sink.stop();
                }
                let Some(pcm) = self.rendered.get_or_render((id, volume)) else {
                    return false;
                };
                sink.play(pcm)
            }
            Backend::Worker(worker) => worker.enqueue(id, volume, interrupt),
        }
    }

    /// Hermes Desktop `playCompletionSound(sessionId)` on `message.complete`.
    pub fn turn_complete(&mut self, session_id: &str, now: Instant) -> bool {
        if self.muted || self.variant == NO_SOUND || self.volume == 0 {
            return false;
        }
        self.claims
            .retain(|_, at| now.duration_since(*at) < CLAIM_INTERVAL);
        let key = format!("sound:{session_id}");
        if self.claims.contains_key(&key) || self.claims.len() >= MAX_CLAIMS {
            return false;
        }
        self.claims.insert(key, now);
        let id = self.variant;
        self.dispatch(id, false)
    }

    /// Hermes Desktop `previewCompletionSound(variantId?)`: bypasses the mute; "None" and 0 % stay
    /// silent. A new preview cuts the one still playing.
    pub fn preview(&mut self, variant: Option<u8>) -> bool {
        let id = resolve_variant(variant.unwrap_or(self.variant) as i64);
        if id == NO_SOUND || self.volume == 0 {
            return false;
        }
        self.dispatch(id, true)
    }
}
