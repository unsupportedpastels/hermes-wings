//! Pure, deterministic gate, pre-roll/tail buffer, backlog cap, and watchdog tracker for
//! client-side `wake.feed` audio streaming.

use std::collections::VecDeque;
use std::time::Duration;

use wings_platform::audio_in::{AudioInError, VOICE_SAMPLE_RATE_HZ, VOICE_STREAM_FRAME_SAMPLES};
use wings_protocol::core::wake::wake_word::{MAX_WAKE_FEED_BYTES, WAKE_SAMPLE_RATE};

/// Target capture rate in Hz (16 kHz mono s16le).
pub(crate) const TARGET_RATE: u32 = VOICE_SAMPLE_RATE_HZ;
/// Nominal frame length in samples (80 ms at 16 kHz).
pub(crate) const DEFAULT_FRAME: usize = VOICE_STREAM_FRAME_SAMPLES;
/// Maximum decoded PCM payload accepted by `wake.feed` per call (64 KB = 2 s).
pub(crate) const MAX_FEED_BYTES: usize = MAX_WAKE_FEED_BYTES;
/// Maximum `i16` samples accepted by `wake.feed` per call (32,000 samples).
pub(crate) const MAX_FEED_SAMPLES: usize = MAX_FEED_BYTES / 2;
/// Normalized peak amplitude threshold separating quiet room noise from speech.
pub(crate) const QUIET_PEAK: f32 = 0.001;
/// Duration of quiet audio retained ahead of speech onset.
pub(crate) const QUIET_PRE_ROLL_MS: usize = 1_000;
/// Duration of quiet audio forwarded after speech ends before returning to idle.
pub(crate) const QUIET_TAIL_MS: usize = 2_000;
/// Consecutive exact-zero frames (~8 s at 80 ms/frame) before tripping the deaf-mic watchdog.
pub(crate) const SILENCE_ZERO_FRAMES: usize = 100;
/// Maximum gap between capture frames before tripping the stall watchdog.
pub(crate) const STALL_TIMEOUT: Duration = Duration::from_millis(3_000);
/// Consecutive `wake.feed` failures (`fed: false` or RPC error) before escalating to a fault.
pub(crate) const MAX_CONSECUTIVE_FEED_FAILURES: usize = 5;
/// Minimum queued frames before emitting a steady-state `wake.feed` batch.
pub(crate) const MIN_FRAMES_PER_FEED: usize = 4;
/// Maximum concurrent in-flight `wake.feed` RPCs.
pub(crate) const MAX_IN_FLIGHT: usize = 3;
/// Maximum queued outbound audio backlog before dropping the oldest frames.
pub(crate) const MAX_BACKLOG_MS: usize = 6_000;

const QUIET_PRE_ROLL_SAMPLES: usize = (TARGET_RATE as usize * QUIET_PRE_ROLL_MS) / 1_000;
const QUIET_TAIL_SAMPLES: usize = (TARGET_RATE as usize * QUIET_TAIL_MS) / 1_000;
const MAX_BACKLOG_SAMPLES: usize = (TARGET_RATE as usize * MAX_BACKLOG_MS) / 1_000;

const DEAF_MSG: &str = "Microphone is silent — check that it is not muted or disconnected";
const STALL_MSG: &str = "Microphone stopped sending audio — wake word turned off";
const STREAM_CLOSED_MSG: &str = "Microphone stream closed unexpectedly";
const FEED_REJECTED_MSG: &str = "Wake word audio was rejected by the server";
const DENIED_MSG: &str = "Microphone access denied — enable it in System Settings";
const UNAVAILABLE_MSG: &str = "Microphone is unavailable — check your audio input device";
const UNSUPPORTED_MSG: &str = "Voice input is not supported on this platform";

const _: () = assert!(TARGET_RATE == WAKE_SAMPLE_RATE);
const _: () = assert!(DEFAULT_FRAME == 1_280);

/// Result of checking whether client microphone capture can run in this environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Preflight {
    Ok,
    Denied,
    Unsupported,
}

/// Terminal fault reported by [`WakeFeedGate`] or the capture/feed loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FeedFault {
    Deaf,
    Stall,
    FeedRejected,
    StreamClosed,
    Audio(AudioInError),
}

/// Formats a user-facing message for an [`AudioInError`].
pub(crate) fn audio_error_text(err: AudioInError) -> String {
    match err {
        AudioInError::Denied => DENIED_MSG.to_owned(),
        AudioInError::Unsupported => UNSUPPORTED_MSG.to_owned(),
        AudioInError::Unavailable => UNAVAILABLE_MSG.to_owned(),
        AudioInError::Backend(_) => err.to_string(),
    }
}

pub(super) fn fault_message(fault: FeedFault, detail: Option<&str>) -> String {
    match fault {
        FeedFault::Deaf => DEAF_MSG.to_owned(),
        FeedFault::Stall => STALL_MSG.to_owned(),
        FeedFault::StreamClosed => STREAM_CLOSED_MSG.to_owned(),
        FeedFault::Audio(err) => audio_error_text(err),
        FeedFault::FeedRejected => match detail.map(str::trim).filter(|s| !s.is_empty()) {
            Some(why) => format!("Wake word audio rejected: {why}"),
            None => FEED_REJECTED_MSG.to_owned(),
        },
    }
}

fn is_loud(peak: u16) -> bool {
    f32::from(peak) >= QUIET_PEAK * 32_768.0
}

fn frame_peak(frame: &[i16]) -> u16 {
    frame.iter().map(|&s| s.unsigned_abs()).max().unwrap_or(0)
}

#[derive(Debug, Default)]
enum GatePhase {
    #[default]
    Quiet,
    Active {
        tail_remaining_samples: usize,
    },
}

/// Pure, deterministic audio gate, pre-roll/tail buffer, backlog cap, and watchdog tracker.
#[derive(Debug, Default)]
pub(crate) struct WakeFeedGate {
    phase: GatePhase,
    pre_roll: VecDeque<Vec<i16>>,
    pre_roll_samples: usize,
    pending: VecDeque<Vec<i16>>,
    backlog_samples: usize,
    flush_tail: bool,
    zero_frames: usize,
    in_flight: usize,
    consecutive_failures: usize,
}

impl WakeFeedGate {
    /// Ingests one PCM frame. Returns [`FeedFault::Deaf`] on [`SILENCE_ZERO_FRAMES`] consecutive
    /// exact-zero frames.
    pub(crate) fn push_frame(&mut self, frame: Vec<i16>) -> Result<(), FeedFault> {
        if frame.is_empty() {
            return Ok(());
        }
        let peak = frame_peak(&frame);
        if peak == 0 {
            self.zero_frames += 1;
            if self.zero_frames >= SILENCE_ZERO_FRAMES {
                return Err(FeedFault::Deaf);
            }
        } else {
            self.zero_frames = 0;
        }
        if is_loud(peak) {
            self.drain_pre_roll();
            self.enqueue(frame);
            self.flush_tail = false;
            self.phase = GatePhase::Active {
                tail_remaining_samples: QUIET_TAIL_SAMPLES,
            };
        } else {
            match self.phase {
                GatePhase::Active {
                    tail_remaining_samples,
                } => {
                    let rem = tail_remaining_samples.saturating_sub(frame.len());
                    self.enqueue(frame);
                    if rem == 0 {
                        self.phase = GatePhase::Quiet;
                        self.flush_tail = !self.pending.is_empty();
                    } else {
                        self.phase = GatePhase::Active {
                            tail_remaining_samples: rem,
                        };
                    }
                }
                GatePhase::Quiet => self.push_pre_roll(frame),
            }
        }
        Ok(())
    }

    fn push_pre_roll(&mut self, frame: Vec<i16>) {
        self.pre_roll_samples += frame.len();
        self.pre_roll.push_back(frame);
        while let Some(front) = self.pre_roll.front() {
            if self.pre_roll_samples.saturating_sub(front.len()) < QUIET_PRE_ROLL_SAMPLES {
                break;
            }
            if let Some(old) = self.pre_roll.pop_front() {
                self.pre_roll_samples -= old.len();
            }
        }
    }

    fn drain_pre_roll(&mut self) {
        self.pre_roll_samples = 0;
        while let Some(frame) = self.pre_roll.pop_front() {
            self.enqueue(frame);
        }
    }

    fn enqueue(&mut self, frame: Vec<i16>) {
        self.backlog_samples += frame.len();
        self.pending.push_back(frame);
        while self.backlog_samples > MAX_BACKLOG_SAMPLES && self.pending.len() > 1 {
            if let Some(old) = self.pending.pop_front() {
                self.backlog_samples -= old.len();
            }
        }
    }

    /// Pops the next outbound PCM batch (bounded by [`MAX_FEED_SAMPLES`]) when pipelining permits.
    pub(crate) fn next_batch(&mut self) -> Option<Vec<i16>> {
        if self.in_flight >= MAX_IN_FLIGHT || self.pending.is_empty() {
            return None;
        }
        if self.pending.len() < MIN_FRAMES_PER_FEED && !self.flush_tail {
            return None;
        }
        let mut batch = Vec::new();
        while let Some(front) = self.pending.front() {
            if !batch.is_empty() && batch.len() + front.len() > MAX_FEED_SAMPLES {
                break;
            }
            if batch.is_empty() && front.len() > MAX_FEED_SAMPLES {
                if let Some(mut huge) = self.pending.pop_front() {
                    let rest = huge.split_off(MAX_FEED_SAMPLES);
                    self.backlog_samples -= huge.len();
                    batch = huge;
                    self.pending.push_front(rest);
                }
                break;
            }
            if let Some(frame) = self.pending.pop_front() {
                self.backlog_samples -= frame.len();
                batch.extend_from_slice(&frame);
            }
        }
        if batch.is_empty() {
            return None;
        }
        if self.pending.is_empty() {
            self.flush_tail = false;
        }
        self.in_flight += 1;
        Some(batch)
    }

    /// Records the completion of one in-flight `wake.feed` RPC.
    pub(crate) fn on_feed_result(&mut self, fed: bool) -> Result<(), FeedFault> {
        self.in_flight = self.in_flight.saturating_sub(1);
        if fed {
            self.consecutive_failures = 0;
            Ok(())
        } else {
            self.consecutive_failures += 1;
            if self.consecutive_failures >= MAX_CONSECUTIVE_FEED_FAILURES {
                Err(FeedFault::FeedRejected)
            } else {
                Ok(())
            }
        }
    }
}
