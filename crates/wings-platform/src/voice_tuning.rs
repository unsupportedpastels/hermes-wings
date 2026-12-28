//! Every number that decides how the microphone signal is cleaned, in one place.
//!
//! The stock echo canceller is set up for laptops in quiet rooms. Desk speakers in a bare room
//! keep ringing for longer than its filter covers, so ours is longer.

use sonora::Config;
use sonora::config::{
    EchoCanceller, EchoCanceller3Config, HighPassFilter, NoiseSuppression, NoiseSuppressionLevel,
};

/// Echo covered by the main filter, in blocks of 4 ms. Stock: 13.
const FILTER_BLOCKS: usize = 30;
/// The faster filter that finds changes. Stock: 13.
const FAST_FILTER_BLOCKS: usize = 20;
/// Longest delay searched, in steps of about 96 ms. Stock: 5.
const DELAY_FILTERS: usize = 6;

/// Speech score from which a 16 ms window counts as speech.
pub const SPEECH_SCORE: f32 = 0.5;

pub(crate) fn processing() -> Config {
    Config {
        high_pass_filter: Some(HighPassFilter::default()),
        echo_canceller: Some(EchoCanceller::default()),
        noise_suppression: Some(NoiseSuppression {
            level: NoiseSuppressionLevel::Moderate,
            ..NoiseSuppression::default()
        }),
        ..Config::default()
    }
}

pub(crate) fn echo() -> EchoCanceller3Config {
    let mut config = EchoCanceller3Config::default();
    config.filter.refined.length_blocks = FILTER_BLOCKS;
    config.filter.coarse.length_blocks = FAST_FILTER_BLOCKS;
    config.delay.num_filters = DELAY_FILTERS;
    config
}
