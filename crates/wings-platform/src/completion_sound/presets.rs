//! Completion-sound preset definitions matching Hermes Desktop `COMPLETION_SOUND_VARIANTS`.

use super::{Osc, Voice};

// Note frequencies, as in Hermes Desktop.
pub(super) const A2: f64 = 110.;
pub(super) const A3: f64 = 220.;
pub(super) const A4: f64 = 440.;
pub(super) const A5: f64 = 880.;
pub(super) const B5: f64 = 987.77;
pub(super) const C3: f64 = 130.81;
pub(super) const C4: f64 = 261.63;
pub(super) const E4: f64 = 329.63;
pub(super) const E5: f64 = 659.25;
pub(super) const E6: f64 = 1318.51;
pub(super) const G4: f64 = 392.;
pub(super) const G5: f64 = 783.99;
pub(super) const C5: f64 = 523.25;
pub(super) const C6: f64 = 1046.5;

fn tone(start: f64, freq: f64, dur: f64, gain: f64, attack: f64, osc: Osc) -> Voice {
    Voice::Tone {
        start,
        freq,
        dur,
        gain,
        attack,
        osc,
    }
}

fn pluck(start: f64, from: f64, to: f64, gain: f64, decay: f64, glide: f64) -> Voice {
    // Hermes Desktop's pluck attack default.
    Voice::Pluck {
        start,
        from,
        to,
        gain,
        decay,
        glide,
        attack: 0.004,
    }
}

fn bloom(
    start: f64,
    freq: f64,
    gain: f64,
    attack: f64,
    hold: f64,
    decay: f64,
    detune: f64,
) -> Voice {
    Voice::Bloom {
        start,
        freq,
        freq_to: None,
        gain,
        attack,
        hold,
        decay,
        detune,
    }
}

/// The voices of one Hermes Desktop preset (`COMPLETION_SOUND_VARIANTS[id].play`).
pub fn preset(id: u8) -> Vec<Voice> {
    use Osc::*;
    match id {
        1 => vec![
            tone(0., E4, 0.22, 0.05, 0.03, Sine),
            tone(0.08, C4, 0.52, 0.07, 0.08, Sine),
            tone(0.08, C3, 0.46, 0.02, 0.1, Sine),
        ],
        2 => vec![
            tone(0., C6, 0.55, 0.032, 0.002, Sine),
            tone(0.01, E5, 0.42, 0.018, 0.004, Sine),
            Voice::Air {
                start: 0.,
                freq: 3200.,
                gain: 0.004,
                decay: 0.1,
                q: 1.4,
            },
        ],
        3 => vec![
            pluck(0., E5, G5, 0.03, 0.14, 0.08),
            bloom(0.04, C5, 0.028, 0.08, 0.04, 0.62, 0.),
            bloom(0.06, G4, 0.014, 0.12, 0.06, 0.55, 0.),
        ],
        4 => vec![
            tone(0., C6, 0.14, 0.045, 0.004, Sine),
            tone(0.1, A5, 0.16, 0.04, 0.004, Sine),
            tone(0.2, G5, 0.22, 0.035, 0.006, Sine),
        ],
        5 => vec![
            Voice::Whoosh {
                start: 0.,
                from: 4200.,
                to: 900.,
                gain: 0.022,
                decay: 0.28,
                q: 0.7,
            },
            tone(0.12, A5, 0.35, 0.02, 0.02, Sine),
        ],
        6 => {
            let mut v: Vec<Voice> = [-14., -5., 0., 7., 12.]
                .iter()
                .enumerate()
                .map(|(i, d)| bloom(i as f64 * 0.03, A3, 0.012, 0.38, 0.12, 1.05, *d))
                .collect();
            v.push(bloom(0.1, E4, 0.008, 0.45, 0.08, 0.9, 3.));
            v
        }
        7 => vec![
            tone(0., C5, 0.16, 0.04, 0.006, Sine),
            tone(0.09, G5, 0.28, 0.042, 0.008, Sine),
            tone(0.09, C4, 0.24, 0.012, 0.01, Sine),
        ],
        8 => vec![
            tone(0., B5, 0.12, 0.038, 0.002, Square),
            tone(0.14, E5, 0.1, 0.028, 0.002, Square),
        ],
        9 => vec![
            Voice::Sweep {
                start: 0.,
                from: 320.,
                to: 2200.,
                gain: 0.024,
                decay: 0.16,
                attack: 0.003,
                osc: Triangle,
            },
            Voice::Sweep {
                start: 0.1,
                from: 480.,
                to: 1400.,
                gain: 0.014,
                decay: 0.12,
                attack: 0.003,
                osc: Sine,
            },
        ],
        10 => [G5, C6, E5, A5]
            .iter()
            .enumerate()
            .map(|(i, f)| {
                tone(
                    i as f64 * 0.13,
                    *f,
                    0.72,
                    0.028 - i as f64 * 0.003,
                    0.003,
                    Sine,
                )
            })
            .collect(),
        11 => vec![
            bloom(0., A3, 0.022, 0.58, 0.16, 1.35, 0.),
            bloom(0.08, E4, 0.01, 0.62, 0.12, 1.2, 4.),
            bloom(0.14, A4, 0.006, 0.68, 0.08, 1.05, -3.),
        ],
        12 => {
            let mut v: Vec<Voice> = [C5, E5, G5, C6]
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    tone(
                        i as f64 * 0.075,
                        *f,
                        0.38,
                        0.034 - i as f64 * 0.004,
                        0.012,
                        Sine,
                    )
                })
                .collect();
            v.push(bloom(0.2, C4, 0.01, 0.18, 0.06, 0.7, 0.));
            v
        }
        13 => vec![
            tone(0., A2, 0.95, 0.036, 0.008, Sine),
            tone(0.42, A3, 0.55, 0.014, 0.01, Sine),
            Voice::Air {
                start: 0.,
                freq: 600.,
                gain: 0.005,
                decay: 0.2,
                q: 0.5,
            },
        ],
        14 => [E6, C6, G5, E5]
            .iter()
            .enumerate()
            .map(|(i, f)| {
                pluck(
                    i as f64 * 0.09,
                    *f,
                    f * 0.998,
                    0.02 - i as f64 * 0.002,
                    0.2,
                    0.06,
                )
            })
            .collect(),
        _ => Vec::new(),
    }
}
