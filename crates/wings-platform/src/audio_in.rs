//! Platform microphone capture producing 16 kHz mono signed 16-bit PCM.
//!
//! Supports both bounded one-shot recording ([`VoiceRecorder::start`]) and continuous
//! fixed-frame streaming ([`VoiceRecorder::start_stream`] → [`VoiceStream`]).
//! Callers in tests must install [`deny_real_audio_in`] so downstream crates
//! (compiled without this crate's `cfg(test)`) never open a real audio device.
//! - macOS: AudioToolbox `AudioQueueNewInput` (`audio_in/macos.rs`).
//! - Linux: `pw-record`, `parec`, or `arecord` subprocess PCM capture (`audio_in/linux.rs`).
//! - Windows: shared-mode WASAPI `IAudioCaptureClient` (`audio_in/windows.rs`).
//! - Other platforms: unsupported stub (`audio_in/stub.rs`).

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
use std::sync::mpsc::TrySendError;
use std::sync::mpsc::{self, Receiver, RecvError, RecvTimeoutError, SyncSender, TryRecvError};
use std::time::Duration;

use crate::audio_out::Pcm;
use crate::voice_capture::Inlet;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as backend;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as backend;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use windows as backend;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
mod stub;
#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
use stub as backend;

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
use backend::{Stream as BackendStream, start_stream as backend_start_stream};

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
struct BackendStream;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn backend_start_stream(_sink: StreamFrameSink) -> Result<BackendStream, AudioInError> {
    Err(AudioInError::Unsupported)
}

/// Capture sample rate in Hz (16 kHz mono s16le).
pub const VOICE_SAMPLE_RATE_HZ: u32 = 16_000;
/// Capture channel count (mono).
pub const VOICE_CHANNELS: u16 = 1;
/// Maximum single recording duration in seconds.
pub const MAX_RECORDING_SECS: usize = 120;
/// Maximum buffered samples per recording (`VOICE_SAMPLE_RATE_HZ * MAX_RECORDING_SECS`).
pub const MAX_SAMPLES: usize = VOICE_SAMPLE_RATE_HZ as usize * MAX_RECORDING_SECS;
/// Fixed frame length in samples emitted by [`VoiceStream`] (80 ms at 16 kHz mono).
pub const VOICE_STREAM_FRAME_SAMPLES: usize = 1_280;
/// Bounded channel capacity in frames for [`VoiceStream`] before excess frames are dropped.
///
/// 128 frames at 80 ms/frame equals 10.24 s (~320 KiB), giving downstream wake-word loops
/// headroom beyond a 6 s backlog window while capping memory under a stalled reader.
pub const VOICE_STREAM_CHANNEL_CAPACITY: usize = 128;

static REAL_AUDIO_IN_DENIED: AtomicBool = AtomicBool::new(false);

/// Forbids opening a real microphone for the rest of this process.
///
/// Downstream binary and integration tests should call this (or
/// [`crate::deny_real_web_view`] / [`wings_protocol::credentials::deny_os_keychain`]) up front
/// because this library's `cfg(test)` flag is inactive when compiled as a dependency.
pub fn deny_real_audio_in() {
    REAL_AUDIO_IN_DENIED.store(true, Ordering::SeqCst);
}

/// Returns `true` when opening a real microphone is forbidden in this process
/// (under `cfg(test)`, after [`deny_real_audio_in`], or when the shared
/// [`crate::real_web_view_denied`] or [`wings_protocol::credentials::os_keychain_denied`]
/// isolation guards are set).
pub fn real_audio_in_denied() -> bool {
    cfg!(test)
        || REAL_AUDIO_IN_DENIED.load(Ordering::SeqCst)
        || crate::real_web_view_denied()
        || wings_protocol::credentials::os_keychain_denied()
}

/// Errors returned when starting or stopping [`VoiceRecorder`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioInError {
    /// Blocked by OS microphone permissions or [`deny_real_audio_in`].
    Denied,
    /// Microphone capture is not supported on this platform.
    Unsupported,
    /// The microphone is currently busy or unavailable.
    Unavailable,
    /// The platform audio backend returned a non-zero status code.
    Backend(i32),
}

impl fmt::Display for AudioInError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied => f.write_str("microphone access denied"),
            Self::Unsupported => {
                f.write_str("microphone capture is not supported on this platform")
            }
            Self::Unavailable => f.write_str("microphone device is unavailable"),
            Self::Backend(code) => write!(f, "microphone backend error ({code})"),
        }
    }
}

impl std::error::Error for AudioInError {}

/// Accumulates arbitrary little-endian s16 PCM bytes or silent sample runs into fixed
/// [`VOICE_STREAM_FRAME_SAMPLES`]-sample frames and forwards them over a bounded channel
/// without blocking the capture thread or callback.
///
/// Sound that is going to be cleaned goes into an [`Inlet`] instead, sample by sample.
pub(super) struct StreamFrameSink {
    inlet: Option<Arc<Inlet>>,
    tx: Option<SyncSender<Result<Vec<i16>, AudioInError>>>,
    dropped_frames: Arc<AtomicU64>,
    pending: Vec<i16>,
    carry: Option<u8>,
}

impl StreamFrameSink {
    pub(super) fn new(
        tx: SyncSender<Result<Vec<i16>, AudioInError>>,
        dropped_frames: Arc<AtomicU64>,
    ) -> Self {
        Self {
            inlet: None,
            tx: Some(tx),
            dropped_frames,
            pending: Vec::new(),
            carry: None,
        }
    }

    fn into_inlet(inlet: Arc<Inlet>) -> Self {
        Self {
            inlet: Some(inlet),
            tx: None,
            dropped_frames: Arc::default(),
            pending: Vec::new(),
            carry: None,
        }
    }

    /// Whether the samples are wanted as soon as they are captured.
    #[cfg(any(
        target_os = "macos",
        all(not(test), any(target_os = "linux", target_os = "windows"))
    ))]
    pub(super) const fn is_live(&self) -> bool {
        self.inlet.is_some()
    }

    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
    fn ensure_pending_capacity(&mut self) {
        if self.pending.capacity() < VOICE_STREAM_FRAME_SAMPLES {
            self.pending
                .reserve_exact(VOICE_STREAM_FRAME_SAMPLES - self.pending.len());
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
    fn flush_if_full(&mut self) -> bool {
        let Some(tx) = self.tx.as_ref() else {
            return false;
        };
        if self.pending.len() < VOICE_STREAM_FRAME_SAMPLES {
            return true;
        }
        let frame = std::mem::take(&mut self.pending);
        match tx.try_send(Ok(frame)) {
            Ok(()) => true,
            Err(TrySendError::Full(item)) => {
                if let Ok(mut dropped) = item {
                    dropped.clear();
                    self.pending = dropped;
                }
                self.dropped_frames.fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(TrySendError::Disconnected(_)) => {
                self.tx = None;
                false
            }
        }
    }

    /// Decodes little-endian `i16` PCM bytes, carrying any odd trailing byte across calls,
    /// and emits each completed 1280-sample frame. Returns `false` once the receiver has
    /// disconnected or a terminal error was sent.
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
    pub(super) fn push_s16le_bytes(&mut self, bytes: &[u8]) -> bool {
        if let Some(inlet) = &self.inlet {
            let mut rest = bytes;
            if let (Some(low), Some((&high, tail))) = (self.carry, bytes.split_first()) {
                inlet.write(std::iter::once(i16::from_le_bytes([low, high])));
                (self.carry, rest) = (None, tail);
            }
            let (pairs, odd) = rest.as_chunks::<2>();
            inlet.write(pairs.iter().map(|&p| i16::from_le_bytes(p)));
            self.carry = odd.first().copied().or(self.carry);
            return !inlet.is_closed();
        }
        if self.tx.is_none() {
            return false;
        }
        let mut rest = bytes;
        if let Some(lo) = self.carry.take() {
            let Some((&hi, tail)) = rest.split_first() else {
                self.carry = Some(lo);
                return true;
            };
            self.ensure_pending_capacity();
            self.pending.push(i16::from_le_bytes([lo, hi]));
            rest = tail;
            if !self.flush_if_full() {
                return false;
            }
        }
        let (pairs, rem) = rest.as_chunks::<2>();
        let mut offset = 0;
        while offset < pairs.len() {
            self.ensure_pending_capacity();
            let need = VOICE_STREAM_FRAME_SAMPLES - self.pending.len();
            let take = need.min(pairs.len() - offset);
            self.pending.extend(
                pairs[offset..offset + take]
                    .iter()
                    .copied()
                    .map(i16::from_le_bytes),
            );
            offset += take;
            if !self.flush_if_full() {
                return false;
            }
        }
        if let Some(&odd) = rem.first() {
            self.carry = Some(odd);
        }
        true
    }

    /// Appends `count` sample-aligned zero samples, emitting each completed 1280-sample frame.
    /// Returns `false` once the receiver has disconnected or a terminal error was sent.
    #[cfg(any(target_os = "windows", test))]
    pub(super) fn push_silence(&mut self, mut count: usize) -> bool {
        if let Some(inlet) = &self.inlet {
            inlet.write(std::iter::repeat_n(0, count));
            return !inlet.is_closed();
        }
        if self.tx.is_none() {
            return false;
        }
        self.carry = None;
        while count > 0 {
            self.ensure_pending_capacity();
            let need = VOICE_STREAM_FRAME_SAMPLES - self.pending.len();
            let take = need.min(count);
            self.pending.resize(self.pending.len() + take, 0);
            count -= take;
            if !self.flush_if_full() {
                return false;
            }
        }
        true
    }

    /// Reports a terminal capture error if the receiver is still connected and has capacity,
    /// then drops the sender so the stream closes as soon as queued items drain.
    ///
    /// Never blocks; if the bounded channel is full, the error is dropped and the receiver
    /// observes channel closure after draining queued frames even while this sink stays alive.
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
    pub(super) fn send_error(&mut self, err: AudioInError) {
        if let Some(inlet) = &self.inlet {
            inlet.fail(err);
        }
        if let Some(tx) = self.tx.take() {
            let _ = tx.try_send(Err(err));
        }
        self.pending.clear();
        self.carry = None;
    }
}

/// Active platform microphone stream emitting fixed [`VOICE_STREAM_FRAME_SAMPLES`]-sample
/// (80 ms) 16 kHz mono signed 16-bit PCM frames over a bounded channel with no duration cap.
///
/// When the receiver falls behind and the bounded channel fills, newly captured frames are
/// dropped without blocking the audio backend; [`Self::dropped_frames`] tracks the count.
/// Dropping this handle or calling [`Self::stop`] closes the receiver first and stops the
/// underlying platform capture backend.
pub struct VoiceStream {
    // Field declaration order is load-bearing: `rx` drops before `inner` so any active
    // backend sender immediately observes disconnection before teardown stops/joins it.
    rx: Receiver<Result<Vec<i16>, AudioInError>>,
    inner: BackendStream,
    dropped_frames: Arc<AtomicU64>,
}

impl fmt::Debug for VoiceStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VoiceStream")
            .field("dropped_frames", &self.dropped_frames())
            .finish_non_exhaustive()
    }
}

impl VoiceStream {
    /// Returns the bounded receiver delivering 1280-sample PCM frames or terminal errors.
    pub fn receiver(&self) -> &Receiver<Result<Vec<i16>, AudioInError>> {
        &self.rx
    }

    /// Blocks until the next 1280-sample frame, terminal backend error, or stream closure.
    pub fn recv(&self) -> Result<Result<Vec<i16>, AudioInError>, RecvError> {
        self.rx.recv()
    }

    /// Attempts to receive the next queued frame or error without blocking.
    pub fn try_recv(&self) -> Result<Result<Vec<i16>, AudioInError>, TryRecvError> {
        self.rx.try_recv()
    }

    /// Waits up to `timeout` for the next 1280-sample frame, terminal error, or closure.
    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<Result<Vec<i16>, AudioInError>, RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }

    /// Returns the total number of frames dropped because the bounded channel was full.
    pub fn dropped_frames(&self) -> u64 {
        self.dropped_frames.load(Ordering::Relaxed)
    }

    /// Stops capturing immediately and releases the underlying platform stream.
    pub fn stop(self) {
        drop(self.rx);
        drop(self.inner);
    }
}

/// An open device that fills an [`Inlet`]. Dropping it closes the device.
pub(crate) struct CaptureStream {
    _device: BackendStream,
}

/// Opens the default microphone for [`crate::voice_capture::VoiceCapture`].
pub(crate) fn open_capture(inlet: Arc<Inlet>) -> Result<CaptureStream, AudioInError> {
    if real_audio_in_denied() {
        return Err(AudioInError::Denied);
    }
    backend_start_stream(StreamFrameSink::into_inlet(inlet))
        .map(|device| CaptureStream { _device: device })
}

/// Whether this PipeWire tool reads and writes raw samples.
#[cfg(target_os = "linux")]
pub(crate) fn pipewire_takes_raw(bin: &std::path::Path) -> bool {
    linux::live::pipewire_takes_raw(bin)
}

/// Active platform microphone recorder yielding 16 kHz mono signed 16-bit [`Pcm`].
pub struct VoiceRecorder {
    inner: backend::Recorder,
}

impl fmt::Debug for VoiceRecorder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VoiceRecorder").finish_non_exhaustive()
    }
}

impl VoiceRecorder {
    /// Returns whether microphone capture is compiled in for the current target OS.
    pub fn is_supported() -> bool {
        backend::is_supported()
    }

    /// Starts capturing 16 kHz mono s16le PCM from the default input device.
    ///
    /// Immediately returns [`AudioInError::Denied`] when [`real_audio_in_denied`] is true.
    pub fn start() -> Result<Self, AudioInError> {
        if real_audio_in_denied() {
            return Err(AudioInError::Denied);
        }
        backend::start().map(|inner| Self { inner })
    }

    /// Starts continuously streaming 16 kHz mono s16le PCM as fixed
    /// [`VOICE_STREAM_FRAME_SAMPLES`]-sample (80 ms) frames with no recording-duration cap.
    ///
    /// Immediately returns [`AudioInError::Denied`] when [`real_audio_in_denied`] is true.
    pub fn start_stream() -> Result<VoiceStream, AudioInError> {
        if real_audio_in_denied() {
            return Err(AudioInError::Denied);
        }
        let (tx, rx) = mpsc::sync_channel(VOICE_STREAM_CHANNEL_CAPACITY);
        let dropped_frames = Arc::new(AtomicU64::new(0));
        let sink = StreamFrameSink::new(tx, Arc::clone(&dropped_frames));
        let inner = backend_start_stream(sink)?;
        Ok(VoiceStream {
            rx,
            inner,
            dropped_frames,
        })
    }

    /// Stops capturing and returns the recorded 16 kHz mono [`Pcm`], ready for [`Pcm::to_wav`].
    pub fn stop(self) -> Result<Pcm, AudioInError> {
        let samples = self.inner.stop()?;
        Ok(Pcm {
            sample_rate: VOICE_SAMPLE_RATE_HZ,
            samples,
        })
    }

    /// Stops capturing and discards any buffered audio samples.
    pub fn cancel(self) {
        self.inner.cancel();
    }
}

#[cfg(test)]
#[path = "audio_in_stream_tests.rs"]
mod stream_tests;

#[cfg(test)]
mod tests {
    use super::*;

    const MAX_DECODED_BYTES: usize = 25 * 1024 * 1024;

    fn assert_send<T: Send>() {}

    #[test]
    fn denied_under_cfg_test_alongside_shared_guards() {
        assert!(real_audio_in_denied());
        assert!(crate::real_web_view_denied());
        assert_eq!(VoiceRecorder::start().unwrap_err(), AudioInError::Denied);
    }

    #[test]
    fn deny_guard_forces_start_denied() {
        assert_send::<VoiceRecorder>();
        deny_real_audio_in();
        assert!(real_audio_in_denied());
        assert_eq!(VoiceRecorder::start().unwrap_err(), AudioInError::Denied);
    }

    #[test]
    fn constants_and_max_wav_fit_under_limit() {
        assert_eq!(VOICE_SAMPLE_RATE_HZ, 16_000);
        assert_eq!(VOICE_CHANNELS, 1);
        assert_eq!(MAX_RECORDING_SECS, 120);
        assert_eq!(MAX_SAMPLES, 16_000 * 120);

        let wav = Pcm {
            sample_rate: VOICE_SAMPLE_RATE_HZ,
            samples: vec![0; MAX_SAMPLES],
        }
        .to_wav();
        assert_eq!(wav.len(), 44 + MAX_SAMPLES * 2);
        assert!(wav.len() <= MAX_DECODED_BYTES);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), VOICE_CHANNELS);
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            VOICE_SAMPLE_RATE_HZ
        );
    }

    // Linux depends on the installed tools and is covered in `linux_tests.rs`.
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn is_supported_matches_target_os() {
        assert_eq!(
            VoiceRecorder::is_supported(),
            cfg!(any(target_os = "macos", target_os = "windows"))
        );
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    #[test]
    fn stub_backend_returns_unsupported() {
        assert_eq!(backend::start().err(), Some(AudioInError::Unsupported));
    }

    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    #[test]
    fn real_backend_start_returns_denied_under_cfg_test() {
        assert_eq!(backend::start().err(), Some(AudioInError::Denied));
    }

    #[test]
    fn error_display_is_non_empty() {
        for err in [
            AudioInError::Denied,
            AudioInError::Unsupported,
            AudioInError::Unavailable,
            AudioInError::Backend(-54),
        ] {
            assert!(!err.to_string().is_empty());
        }
    }
}
