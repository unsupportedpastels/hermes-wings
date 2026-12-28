//! A microphone whose sound is cleaned as it arrives, for conversations and dictation.
//!
//! The capture callback only copies samples into a [`Track`]. A worker reads them 10 ms at a time,
//! pairs each with what was playing, and cleans it. If cleaning fails or cannot keep up, the raw
//! sound goes on instead, so a call never stops because of it.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::time::Duration;

use crate::audio_in::{AudioInError, CaptureStream, open_capture};
use crate::audio_out::Pcm;
use crate::audio_ref::{FRAME, MIC_RATE, Reference};
use crate::audio_track::{Track, now_ns};
use crate::voice_clean::{Cleaner, Heard, Refused, WINDOW};

/// Eight seconds; the worker is normally a few milliseconds behind.
const TRACK: usize = MIC_RATE as usize * 8;
const POLL: Duration = Duration::from_millis(4);
/// Unread sound beyond this means cleaning cannot keep up.
const BEHIND: u64 = MIC_RATE as u64 * 3 / 10;
/// Failures after which this microphone is no longer cleaned.
const GIVE_UP: u32 = 5;
const NS_PER_SAMPLE: u64 = 1_000_000_000 / MIC_RATE as u64;
/// Set to a directory to keep what the microphone heard, what was played and the cleaned result.
const DEBUG_DIR: &str = "HERMES_WINGS_VOICE_DEBUG_DIR";
const DEBUG_SAMPLES: usize = MIC_RATE as usize * 60 * 5;

/// Where a capture backend leaves its samples. Safe to use from an audio callback.
#[derive(Debug)]
pub(crate) struct Inlet {
    track: Track,
    closed: AtomicBool,
    /// 0 when nothing went wrong, else a code for [`AudioInError`].
    error: AtomicU32,
    code: AtomicI32,
}

impl Inlet {
    fn new() -> Self {
        Self {
            track: Track::new(TRACK),
            closed: AtomicBool::new(false),
            error: AtomicU32::new(0),
            code: AtomicI32::new(0),
        }
    }

    pub(crate) fn write(&self, samples: impl ExactSizeIterator<Item = i16>) {
        self.track.write(samples, now_ns());
    }

    pub(crate) fn fail(&self, error: AudioInError) {
        let kind = match error {
            AudioInError::Denied => 1,
            AudioInError::Unsupported => 2,
            AudioInError::Unavailable => 3,
            AudioInError::Backend(code) => {
                self.code.store(code, Ordering::Relaxed);
                4
            }
        };
        self.error.store(kind, Ordering::Release);
    }

    fn error(&self) -> Option<AudioInError> {
        Some(match self.error.load(Ordering::Acquire) {
            0 => return None,
            1 => AudioInError::Denied,
            2 => AudioInError::Unsupported,
            3 => AudioInError::Unavailable,
            _ => AudioInError::Backend(self.code.load(Ordering::Relaxed)),
        })
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

/// An open microphone. Dropping it closes the device and stops all processing.
pub struct VoiceCapture {
    // Closed before the reader stops, so no callback outlives it.
    _device: Option<CaptureStream>,
    inlet: Arc<Inlet>,
    reader: Reader,
}

impl std::fmt::Debug for VoiceCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoiceCapture").finish_non_exhaustive()
    }
}

impl VoiceCapture {
    /// Opens the default microphone. Blocks while the device starts.
    pub fn open() -> Result<Self, AudioInError> {
        let inlet = Arc::new(Inlet::new());
        let device = open_capture(Arc::clone(&inlet))?;
        Ok(Self {
            _device: Some(device),
            reader: Reader::new(Debug::from_env()),
            inlet,
        })
    }

    /// Waits up to `timeout` for the next 32 ms. `Ok(None)` when nothing came. Does the cleaning,
    /// so call it from a worker.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<Heard>, AudioInError> {
        let until = now_ns() + timeout.as_nanos() as u64;
        loop {
            if let Some(heard) = self.reader.step(&self.inlet) {
                return Ok(Some(heard));
            }
            if self.reader.waiting(&self.inlet) {
                continue;
            }
            if let Some(error) = self.inlet.error() {
                return Err(error);
            }
            if now_ns() >= until {
                return Ok(None);
            }
            std::thread::sleep(POLL);
        }
    }
}

impl Drop for VoiceCapture {
    fn drop(&mut self) {
        self.inlet.closed.store(true, Ordering::Release);
    }
}

/// The worker's half, which tests drive without a device.
struct Reader {
    at: u64,
    reference: Reference,
    cleaner: Option<Cleaner>,
    failures: u32,
    /// Cleaning was skipped to catch up. One slow moment counts once, however long it is.
    late: bool,
    raw: Vec<i16>,
    debug: Option<Debug>,
}

impl Reader {
    fn new(debug: Option<Debug>) -> Self {
        Self {
            at: 0,
            reference: Reference::new(),
            cleaner: Some(Cleaner::new()),
            failures: 0,
            late: false,
            raw: Vec::new(),
            debug,
        }
    }

    fn waiting(&self, inlet: &Inlet) -> bool {
        inlet.track.head().0 >= self.at + FRAME as u64
    }

    /// Handles the next 10 ms, if they are there.
    fn step(&mut self, inlet: &Inlet) -> Option<Heard> {
        let (written, stamp) = inlet.track.head();
        // Sound that was overwritten before it was read is gone.
        self.at = self
            .at
            .max(written.saturating_sub(inlet.track.len() as u64));
        let left = written.saturating_sub(self.at);
        if left < FRAME as u64 {
            return None;
        }
        let mic = std::array::from_fn(|i| inlet.track.get((self.at + i as u64) as i64, written));
        self.at += FRAME as u64;
        // The samples behind this frame arrived after it was spoken.
        let time = stamp.saturating_sub((written - self.at) * NS_PER_SAMPLE);
        let played = self.reference.frame(time);
        let behind = left > BEHIND;
        let heard = self.clean(&mic, &played, behind);
        if let Some(debug) = &mut self.debug {
            debug.add(&mic, &played, heard.as_ref());
        }
        heard
    }

    fn clean(&mut self, mic: &[i16; FRAME], played: &[i16; FRAME], behind: bool) -> Option<Heard> {
        // Raw sound collected while behind goes out first.
        if self.raw.is_empty() {
            if behind && !self.late {
                self.start_over();
            }
            self.late = behind;
            if let Some(cleaner) = self.cleaner.as_mut().filter(|_| !behind) {
                match cleaner.push(mic, played) {
                    Ok(heard) => return heard,
                    Err(Refused) => self.start_over(),
                }
            }
        }
        self.raw.extend(mic);
        // The first length made of whole frames and whole windows: 80 ms.
        let whole = self.raw.len().is_multiple_of(WINDOW);
        whole.then(|| Heard::raw(std::mem::take(&mut self.raw)))
    }

    /// Forgets what the canceller learned, which no longer fits; gives it up when that recurs.
    fn start_over(&mut self) {
        self.failures += 1;
        self.cleaner = (self.failures < GIVE_UP).then(Cleaner::new);
    }
}

/// Recordings kept on this computer to look into echo problems. Off unless the user asks.
struct Debug {
    dir: PathBuf,
    tracks: [(&'static str, Vec<i16>); 3],
}

impl Debug {
    fn from_env() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os(DEBUG_DIR)?);
        dir.is_dir().then(|| Self::new(dir))
    }

    fn new(dir: PathBuf) -> Self {
        let tracks = ["microphone", "played", "cleaned"].map(|name| (name, Vec::new()));
        Self { dir, tracks }
    }

    fn add(&mut self, mic: &[i16], played: &[i16], heard: Option<&Heard>) {
        if self.tracks[0].1.len() >= DEBUG_SAMPLES {
            return;
        }
        self.tracks[0].1.extend(mic);
        self.tracks[1].1.extend(played);
        if let Some(heard) = heard {
            let clean = if heard.clean.is_empty() {
                &heard.samples
            } else {
                &heard.clean
            };
            self.tracks[2].1.extend(clean);
        }
    }
}

impl Drop for Debug {
    fn drop(&mut self) {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let stamp = stamp.map_or(0, |d| d.as_secs());
        for (name, samples) in &mut self.tracks {
            let pcm = Pcm {
                sample_rate: MIC_RATE,
                samples: std::mem::take(samples),
            };
            let file = self.dir.join(format!("wings-voice-{stamp}-{name}.wav"));
            let _ = write_private(&file, &pcm.to_wav());
        }
    }
}

fn write_private(file: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(file)?, bytes)
}

#[cfg(test)]
#[path = "voice_capture_tests.rs"]
mod tests;
