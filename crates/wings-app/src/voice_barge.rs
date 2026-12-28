//! Tells the user talking over a turn from everything else the microphone picks up.
//!
//! Normally the sound was cleaned first: Hermes' own voice is gone from it and each window has a
//! speech score, so a normal voice is enough and little time is needed to be sure. When it could
//! not be cleaned, loudness is all there is, and the user has to be louder than the loudspeakers.
//! What is left of the reply raises the bar in both cases.

use std::collections::VecDeque;

use wings_platform::voice_tuning::SPEECH_SCORE;

/// Loudness that counts as speech when nothing better is known.
pub(crate) const SPEECH_LEVEL: f32 = 0.075;
/// Below this even a clear voice is somebody in another room.
const FAINT_LEVEL: f32 = 0.02;
const CALIBRATION_MS: u64 = 400;
/// How long a voice has to last: as on Desktop where echo is canceled, and longer where not.
const CLEAN_SUSTAINED_MS: u64 = 180;
const RAW_SUSTAINED_MS: u64 = 300;
const CLEAN_MAJORITY: f32 = 0.6;
const RAW_MAJORITY: f32 = 0.8;
const FLOOR_MULTIPLIER: f32 = 3.5;
const FLOOR_SAMPLES: usize = 200;
const DEFAULT_MULTIPLIER: f32 = 3.0;
/// Trigger while a reply plays, for cleaned and for raw sound.
const CLEAN_PLAYBACK_TRIGGER: f32 = 0.035;
const PLAYBACK_TRIGGER: f32 = 0.14;
const PLAYBACK_CEILING: f32 = 0.37;
const PLAYBACK_GRACE_MS: u64 = 500;
/// How far above the measured rest of the reply a voice must be.
const BLEED_MARGIN: f32 = 1.5;
/// Share of the measured rest kept from one window to the next; the canceller keeps improving.
const BLEED_KEPT: f32 = 0.99;

/// One 16 ms window of the microphone.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Reading {
    pub(crate) level: f32,
    /// How much it sounds like speech, or `None` for sound that was not cleaned.
    pub(crate) speech: Option<f32>,
}

impl Reading {
    pub(crate) fn is_speech(self) -> bool {
        match self.speech {
            Some(score) => score >= SPEECH_SCORE && self.level >= FAINT_LEVEL,
            None => self.level >= SPEECH_LEVEL,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Monitor {
    floor: VecDeque<f32>,
    calibrating_since: Option<u64>,
    locked: bool,
    was_playing: bool,
    grace_until: u64,
    bleed: f32,
    recent: VecDeque<(u64, bool)>,
}

impl Monitor {
    fn quiet_floor(&self) -> f32 {
        let mut sorted: Vec<f32> = self.floor.iter().copied().collect();
        sorted.sort_by(f32::total_cmp);
        sorted.get(sorted.len() / 2).copied().unwrap_or(0.0)
    }

    fn sample_floor(&mut self, level: f32) {
        self.floor.push_back(level);
        if self.floor.len() > FLOOR_SAMPLES {
            self.floor.pop_front();
        }
    }

    /// The level a voice has to reach now. `scale` is the user's own setting.
    fn trigger(&mut self, reading: Reading, now: u64, playing: bool, scale: f32) -> f32 {
        let floor = self.quiet_floor() * FLOOR_MULTIPLIER * scale;
        let Reading { level, speech } = reading;
        if speech.is_none() {
            if !playing {
                return SPEECH_LEVEL.max(floor);
            }
            if now < self.grace_until {
                self.bleed = self.bleed.max(level);
            }
            return SPEECH_LEVEL
                .max(floor)
                .max(PLAYBACK_TRIGGER * scale)
                .min(PLAYBACK_CEILING)
                .max(self.bleed * BLEED_MARGIN);
        }
        if !playing {
            return (FAINT_LEVEL * scale).max(floor);
        }
        self.bleed *= BLEED_KEPT;
        if !reading.is_speech() || now < self.grace_until {
            self.bleed = self.bleed.max(level);
        }
        (CLEAN_PLAYBACK_TRIGGER * scale)
            .max(floor)
            .max(self.bleed * BLEED_MARGIN)
            .min(PLAYBACK_CEILING)
    }

    /// Feeds one reading; true once the user has clearly been talking.
    pub(crate) fn hears_user(
        &mut self,
        reading: Reading,
        now: u64,
        playing: bool,
        multiplier: Option<f32>,
    ) -> bool {
        let level = reading.level;
        let scale = multiplier.map_or(1.0, |m| m / DEFAULT_MULTIPLIER);
        if playing && !self.was_playing {
            (self.grace_until, self.bleed) = (now + PLAYBACK_GRACE_MS, 0.0);
        }
        self.was_playing = playing;
        if !self.locked {
            if !playing {
                self.sample_floor(level);
                let since = *self.calibrating_since.get_or_insert(now);
                self.locked = now - since >= CALIBRATION_MS;
            } else {
                self.locked = true;
            }
        }
        let trigger = self.trigger(reading, now, playing, scale);
        if !playing && self.locked && level < trigger {
            self.sample_floor(level);
        }
        let voice = reading.speech.is_none_or(|score| score >= SPEECH_SCORE);
        let above = self.locked && voice && level >= trigger && now >= self.grace_until;
        let (sustained, majority) = if reading.speech.is_some() {
            (CLEAN_SUSTAINED_MS, CLEAN_MAJORITY)
        } else {
            (RAW_SUSTAINED_MS, RAW_MAJORITY)
        };
        self.recent.push_back((now, above));
        while self.recent.front().is_some_and(|r| now - r.0 > sustained) {
            self.recent.pop_front();
        }
        let span = now - self.recent.front().map_or(now, |r| r.0);
        let loud = self.recent.iter().filter(|r| r.1).count() as f32;
        above
            && span as f32 >= sustained as f32 * 0.8
            && loud >= self.recent.len() as f32 * majority
    }
}
