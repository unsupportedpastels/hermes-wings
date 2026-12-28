//! Windows microphone capture via shared-mode WASAPI (`windows` 0.62.2, zero extra features).
//!
//! Captures 16 kHz mono signed 16-bit PCM on a dedicated MTA worker thread using
//! `IMMDeviceEnumerator` (`eCapture`/`eConsole`, loopback-free) with
//! `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY`.
//! Polls packets at 10 ms via `Receiver::recv_timeout` so `stop`, `cancel`, and `Drop` wake the
//! worker immediately without adding `Win32_System_Threading`.

#[cfg(not(test))]
use std::ptr;
use std::sync::mpsc::SyncSender;
#[cfg(not(test))]
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
#[cfg(not(test))]
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_ACCESSDENIED, ERROR_NOT_FOUND};
#[cfg(not(test))]
use windows::Win32::Foundation::{S_FALSE, S_OK};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_DEVICE_INVALIDATED,
    AUDCLNT_E_ENDPOINT_CREATE_FAILED, AUDCLNT_E_RESOURCES_INVALIDATED,
    AUDCLNT_E_SERVICE_NOT_RUNNING, AUDCLNT_E_UNSUPPORTED_FORMAT, WAVE_FORMAT_PCM, WAVEFORMATEX,
};
#[cfg(not(test))]
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient, IAudioClient,
    IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eConsole,
};
#[cfg(not(test))]
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
#[cfg(not(test))]
use windows::core::Error;
use windows::core::HRESULT;

#[cfg(not(test))]
use super::MAX_SAMPLES;
use super::{
    AudioInError, StreamFrameSink, VOICE_CHANNELS, VOICE_SAMPLE_RATE_HZ, real_audio_in_denied,
};
#[cfg(not(test))]
use crate::audio_watch::{CHECK, EndpointId, default_endpoint};

/// 200 ms shared-mode capture buffer in 100-nanosecond units.
#[cfg(not(test))]
const BUFFER_DURATION_HNS: i64 = 2_000_000;
/// Upper bound on samples consumed from a single WASAPI streaming packet (1 s at 16 kHz).
#[cfg(not(test))]
const STREAM_MAX_PACKET_FRAMES: usize = VOICE_SAMPLE_RATE_HZ as usize;
#[cfg(not(test))]
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const SILENT_FLAG: u32 = AUDCLNT_BUFFERFLAGS_SILENT.0 as u32;

const fn voice_wave_format() -> WAVEFORMATEX {
    let block_align = VOICE_CHANNELS * 2;
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: VOICE_CHANNELS,
        nSamplesPerSec: VOICE_SAMPLE_RATE_HZ,
        nAvgBytesPerSec: VOICE_SAMPLE_RATE_HZ * (block_align as u32),
        nBlockAlign: block_align,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

const fn is_silent_packet(flags: u32, data_is_null: bool) -> bool {
    (flags & SILENT_FLAG) != 0 || data_is_null
}

fn clamped_packet_frames(frames: u32, current_len: usize, max_samples: usize) -> usize {
    let remaining = max_samples.saturating_sub(current_len);
    (frames as usize)
        .min(remaining)
        .min((isize::MAX as usize) / 2)
}

fn finalize_capture_result(
    samples: Vec<i16>,
    capture_err: Option<AudioInError>,
) -> Result<Vec<i16>, AudioInError> {
    if samples.is_empty()
        && let Some(err) = capture_err
    {
        return Err(err);
    }
    Ok(samples)
}

fn append_s16le(bytes: &[u8], out: &mut Vec<i16>, max_samples: usize) {
    let take = (bytes.len() / 2).min(max_samples.saturating_sub(out.len()));
    out.extend(
        bytes[..take * 2]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(i16::from_le_bytes),
    );
}

fn map_hresult(hr: HRESULT) -> AudioInError {
    if hr == E_ACCESSDENIED {
        AudioInError::Denied
    } else if hr == ERROR_NOT_FOUND.to_hresult()
        || hr == AUDCLNT_E_DEVICE_IN_USE
        || hr == AUDCLNT_E_DEVICE_INVALIDATED
        || hr == AUDCLNT_E_ENDPOINT_CREATE_FAILED
        || hr == AUDCLNT_E_RESOURCES_INVALIDATED
        || hr == AUDCLNT_E_SERVICE_NOT_RUNNING
        || hr == AUDCLNT_E_UNSUPPORTED_FORMAT
    {
        AudioInError::Unavailable
    } else {
        AudioInError::Backend(hr.0)
    }
}

#[cfg(not(test))]
fn map_error(err: Error) -> AudioInError {
    map_hresult(err.code())
}

/// RAII guard paired with `CoInitializeEx(None, COINIT_MULTITHREADED)`.
///
/// Constructed only when `CoInitializeEx` returns `S_OK` or `S_FALSE`, so `Drop` balances it on
/// the same thread after all COM interfaces created inside [`run_wasapi_capture`] have dropped.
#[cfg(not(test))]
struct ComGuard;

#[cfg(not(test))]
impl ComGuard {
    fn init() -> Result<Self, AudioInError> {
        // SAFETY: Initializes COM as multithreaded on this dedicated worker thread; reserved is null.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self)
        } else {
            Err(map_hresult(hr))
        }
    }
}

#[cfg(not(test))]
impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: `ComGuard` is constructed only after `S_OK`/`S_FALSE` `CoInitializeEx` on this
        // thread, and every WASAPI COM interface lives in an inner call frame dropped first.
        unsafe { CoUninitialize() };
    }
}

/// A running stream and the device it belongs to.
#[cfg(not(test))]
struct Opened {
    enumerator: IMMDeviceEnumerator,
    id: EndpointId,
    client: IAudioClient,
    capture: IAudioCaptureClient,
}

#[cfg(not(test))]
fn open_capture_stream() -> Result<Opened, AudioInError> {
    // SAFETY: COM is initialized on this thread; `MMDeviceEnumerator` is a valid system CLSID.
    let enumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) };
    let enumerator: IMMDeviceEnumerator = enumerator.map_err(map_error)?;
    let id = default_endpoint(&enumerator, eCapture).map_err(map_error)?;
    // SAFETY: `enumerator` is a live COM interface; requests the default non-loopback capture mic.
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) };
    let device = device.map_err(map_error)?;
    // SAFETY: `device` is a live COM interface; `None` requests default `IAudioClient` activation.
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(map_error)?;
    let format = voice_wave_format();
    let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    // SAFETY: `format` is a valid `WAVEFORMATEX` kept alive across `Initialize`; `flags` excludes
    // loopback and `None` uses the default audio session.
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            BUFFER_DURATION_HNS,
            0,
            &raw const format,
            None,
        )
    }
    .map_err(map_error)?;
    // SAFETY: `client` was initialized above on this capture thread.
    let capture: IAudioCaptureClient = unsafe { client.GetService() }.map_err(map_error)?;
    // SAFETY: `client` is initialized and not yet started.
    unsafe { client.Start() }.map_err(map_error)?;
    Ok(Opened {
        enumerator,
        id,
        client,
        capture,
    })
}

#[cfg(not(test))]
enum CaptureSink<'a> {
    Buffered {
        samples: &'a mut Vec<i16>,
        max_samples: usize,
    },
    Stream(&'a mut StreamFrameSink),
}

#[cfg(not(test))]
enum CaptureMode {
    Buffered,
    Stream(StreamFrameSink),
}

#[cfg(not(test))]
fn drain_packets(
    capture: &IAudioCaptureClient,
    sink: &mut CaptureSink<'_>,
) -> Result<bool, AudioInError> {
    loop {
        if let CaptureSink::Buffered {
            samples,
            max_samples,
        } = sink
            && samples.len() >= *max_samples
        {
            return Ok(true);
        }
        // SAFETY: `capture` is a live `IAudioCaptureClient` on the owning COM thread.
        let packet_frames = unsafe { capture.GetNextPacketSize() }.map_err(map_error)?;
        if packet_frames == 0 {
            return Ok(false);
        }
        let mut data: *mut u8 = ptr::null_mut();
        let mut frames: u32 = 0;
        let mut flags: u32 = 0;
        // SAFETY: All out-pointers are valid and aligned; optional position pointers are null.
        unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None) }
            .map_err(map_error)?;
        if frames == 0 {
            return Ok(false);
        }
        let take = match sink {
            CaptureSink::Buffered {
                samples,
                max_samples,
            } => clamped_packet_frames(frames, samples.len(), *max_samples),
            CaptureSink::Stream(_) => clamped_packet_frames(frames, 0, STREAM_MAX_PACKET_FRAMES),
        };
        let mut stop = false;
        if is_silent_packet(flags, data.is_null()) {
            match sink {
                CaptureSink::Buffered { samples, .. } => samples.resize(samples.len() + take, 0),
                CaptureSink::Stream(stream_sink) => stop = !stream_sink.push_silence(take),
            }
        } else if take > 0 {
            let byte_len = take * 2;
            // SAFETY: WASAPI guarantees `data` is readable for `frames * nBlockAlign` (`frames * 2`)
            // bytes until `ReleaseBuffer`; `clamped_packet_frames` guarantees `take <= frames` and
            // `byte_len <= isize::MAX`, and `data` is non-null per `is_silent_packet`.
            let bytes = unsafe { std::slice::from_raw_parts(data, byte_len) };
            match sink {
                CaptureSink::Buffered {
                    samples,
                    max_samples,
                } => append_s16le(bytes, samples, *max_samples),
                CaptureSink::Stream(stream_sink) => stop = !stream_sink.push_s16le_bytes(bytes),
            }
        }
        // SAFETY: Releases the exact `frames` count returned by the paired `GetBuffer` call above.
        unsafe { capture.ReleaseBuffer(frames) }.map_err(map_error)?;
        if stop {
            return Ok(true);
        }
    }
}

#[cfg(not(test))]
fn drain_buffered_loop(
    capture: &IAudioCaptureClient,
    stop_rx: &Receiver<bool>,
) -> (Vec<i16>, bool, Option<AudioInError>) {
    let mut samples = Vec::with_capacity(VOICE_SAMPLE_RATE_HZ as usize * 4);
    let mut discard = false;
    let mut capture_err = None;
    loop {
        let mut sink = CaptureSink::Buffered {
            samples: &mut samples,
            max_samples: MAX_SAMPLES,
        };
        match drain_packets(capture, &mut sink) {
            Ok(true) => break,
            Ok(false) => {}
            Err(err) => {
                capture_err = Some(err);
                break;
            }
        }
        match stop_rx.recv_timeout(POLL_INTERVAL) {
            Ok(should_discard) => {
                discard = should_discard;
                break;
            }
            Err(RecvTimeoutError::Disconnected) => {
                discard = true;
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    (samples, discard, capture_err)
}

#[cfg(not(test))]
fn run_wasapi_capture(
    stop_rx: &Receiver<bool>,
    ready_tx: &SyncSender<Result<(), AudioInError>>,
    mode: CaptureMode,
) -> Result<Vec<i16>, AudioInError> {
    let Opened {
        enumerator,
        id,
        client,
        capture,
    } = match open_capture_stream() {
        Ok(opened) => opened,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return Err(err);
        }
    };
    let _ = ready_tx.send(Ok(()));

    let (buffered, _held_sink) = match mode {
        CaptureMode::Buffered => (Some(drain_buffered_loop(&capture, stop_rx)), None),
        CaptureMode::Stream(mut sink) => {
            let mut checked = Instant::now();
            loop {
                if sink.is_live() && checked.elapsed() >= CHECK {
                    checked = Instant::now();
                    // The user chose another microphone: whoever listens opens that one.
                    if default_endpoint(&enumerator, eCapture).is_ok_and(|now| now != id) {
                        sink.send_error(AudioInError::Unavailable);
                        break;
                    }
                }
                match drain_packets(&capture, &mut CaptureSink::Stream(&mut sink)) {
                    Ok(true) => break,
                    Ok(false) => {}
                    Err(err) => {
                        sink.send_error(err);
                        break;
                    }
                }
                match stop_rx.recv_timeout(POLL_INTERVAL) {
                    Ok(_) | Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {}
                }
            }
            (None, Some(sink))
        }
    };

    // SAFETY: `client` was started in `open_capture_stream`; stopping freezes the packet queue
    // before draining any remaining captured frames (in buffered mode).
    let _ = unsafe { client.Stop() };
    let Some((mut samples, discard, mut capture_err)) = buffered else {
        return Ok(Vec::new());
    };
    if discard {
        return Ok(Vec::new());
    }
    if capture_err.is_none()
        && let Err(err) = drain_packets(
            &capture,
            &mut CaptureSink::Buffered {
                samples: &mut samples,
                max_samples: MAX_SAMPLES,
            },
        )
    {
        capture_err = Some(err);
    }
    finalize_capture_result(samples, capture_err)
}

#[cfg(not(test))]
fn start_capture_thread(mode: CaptureMode) -> Result<Recorder, AudioInError> {
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
    let (stop_tx, stop_rx) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::Builder::new()
        .name("wings-audio-in".to_owned())
        .spawn(move || {
            let _com = match ComGuard::init() {
                Ok(guard) => guard,
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                    return Err(err);
                }
            };
            run_wasapi_capture(&stop_rx, &ready_tx, mode)
        })
        .map_err(|_| AudioInError::Unavailable)?;

    match ready_rx.recv() {
        Ok(Ok(())) => Ok(Recorder {
            stop_tx: Some(stop_tx),
            worker: Some(worker),
        }),
        Ok(Err(err)) => {
            let _ = worker.join();
            Err(err)
        }
        Err(_) => {
            let _ = worker.join();
            Err(AudioInError::Unavailable)
        }
    }
}

pub(super) struct Recorder {
    stop_tx: Option<SyncSender<bool>>,
    worker: Option<JoinHandle<Result<Vec<i16>, AudioInError>>>,
}

pub(super) struct Stream {
    inner: Recorder,
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.inner.teardown(true);
    }
}

pub(super) fn is_supported() -> bool {
    true
}

pub(super) fn start() -> Result<Recorder, AudioInError> {
    if real_audio_in_denied() {
        return Err(AudioInError::Denied);
    }
    #[cfg(test)]
    {
        Err(AudioInError::Denied)
    }
    #[cfg(not(test))]
    {
        start_capture_thread(CaptureMode::Buffered)
    }
}

pub(super) fn start_stream(sink: StreamFrameSink) -> Result<Stream, AudioInError> {
    if real_audio_in_denied() {
        return Err(AudioInError::Denied);
    }
    #[cfg(test)]
    {
        let _ = sink;
        Err(AudioInError::Denied)
    }
    #[cfg(not(test))]
    {
        start_capture_thread(CaptureMode::Stream(sink)).map(|inner| Stream { inner })
    }
}

impl Recorder {
    fn teardown(&mut self, discard: bool) -> Result<Vec<i16>, AudioInError> {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(discard);
        }
        match self.worker.take() {
            Some(handle) => handle.join().unwrap_or(Err(AudioInError::Unavailable)),
            None => Ok(Vec::new()),
        }
    }

    pub(super) fn stop(mut self) -> Result<Vec<i16>, AudioInError> {
        self.teardown(false)
    }

    pub(super) fn cancel(mut self) {
        let _ = self.teardown(true);
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.teardown(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_is_denied_under_cfg_test_and_supported_flag_is_true() {
        assert!(is_supported());
        assert_eq!(start().err(), Some(AudioInError::Denied));
    }

    #[test]
    fn wave_format_describes_16khz_mono_pcm16() {
        let fmt = voice_wave_format();
        let tag = fmt.wFormatTag;
        let channels = fmt.nChannels;
        let rate = fmt.nSamplesPerSec;
        let avg = fmt.nAvgBytesPerSec;
        let align = fmt.nBlockAlign;
        let bits = fmt.wBitsPerSample;
        let extra = fmt.cbSize;
        assert_eq!(tag, 1);
        assert_eq!(channels, 1);
        assert_eq!(rate, 16_000);
        assert_eq!(avg, 32_000);
        assert_eq!(align, 2);
        assert_eq!(bits, 16);
        assert_eq!(extra, 0);
    }

    #[test]
    fn silent_flag_and_s16le_append_handle_caps() {
        assert!(!is_silent_packet(0, false));
        assert!(is_silent_packet(SILENT_FLAG, false));
        assert!(is_silent_packet(0, true));

        let mut out = Vec::new();
        append_s16le(&[0x01, 0x00, 0xff, 0xff, 0x00, 0x80, 0xaa], &mut out, 2);
        assert_eq!(out, [1, -1]);
        append_s16le(&[0x02, 0x00], &mut out, 2);
        assert_eq!(out, [1, -1]);
    }

    #[test]
    fn clamped_packet_frames_bounds_by_remaining_and_slice_limit() {
        assert_eq!(clamped_packet_frames(0, 0, 1_920_000), 0);
        assert_eq!(clamped_packet_frames(100, 0, 1_000), 100);
        assert_eq!(clamped_packet_frames(100, 950, 1_000), 50);
        assert_eq!(clamped_packet_frames(100, 1_000, 1_000), 0);
        assert_eq!(clamped_packet_frames(100, 1_005, 1_000), 0);
        assert_eq!(clamped_packet_frames(u32::MAX, 0, 1_920_000), 1_920_000);
        assert_eq!(clamped_packet_frames(u32::MAX, 1_919_990, 1_920_000), 10);
        let max_take = clamped_packet_frames(u32::MAX, 0, usize::MAX);
        assert!(
            max_take
                .checked_mul(2)
                .is_some_and(|bytes| bytes <= isize::MAX as usize)
        );

        assert_eq!(
            finalize_capture_result(Vec::new(), Some(AudioInError::Unavailable)),
            Err(AudioInError::Unavailable)
        );
        assert_eq!(
            finalize_capture_result(vec![1], Some(AudioInError::Unavailable)),
            Ok(vec![1])
        );
        assert_eq!(finalize_capture_result(Vec::new(), None), Ok(Vec::new()));
    }

    #[test]
    fn map_hresult_classifies_denied_unavailable_and_backend() {
        assert_eq!(map_hresult(E_ACCESSDENIED), AudioInError::Denied);
        for hr in [
            ERROR_NOT_FOUND.to_hresult(),
            AUDCLNT_E_DEVICE_IN_USE,
            AUDCLNT_E_DEVICE_INVALIDATED,
            AUDCLNT_E_ENDPOINT_CREATE_FAILED,
            AUDCLNT_E_RESOURCES_INVALIDATED,
            AUDCLNT_E_SERVICE_NOT_RUNNING,
            AUDCLNT_E_UNSUPPORTED_FORMAT,
        ] {
            assert_eq!(map_hresult(hr), AudioInError::Unavailable, "{hr:?}");
        }
        let fail = HRESULT(0x8000_4005_u32 as i32);
        assert_eq!(map_hresult(fail), AudioInError::Backend(fail.0));
    }

    #[test]
    fn recorder_stop_cancel_and_drop_signal_worker() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let rec = Recorder {
            stop_tx: Some(tx),
            worker: Some(std::thread::spawn(move || {
                assert_eq!(rx.recv(), Ok(false));
                Ok(vec![42, -7])
            })),
        };
        assert_eq!(rec.stop(), Ok(vec![42, -7]));

        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let rec = Recorder {
            stop_tx: Some(tx),
            worker: Some(std::thread::spawn(move || {
                assert_eq!(rx.recv(), Ok(true));
                Ok(Vec::new())
            })),
        };
        rec.cancel();

        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let rec = Recorder {
            stop_tx: Some(tx),
            worker: Some(std::thread::spawn(move || {
                assert_eq!(rx.recv(), Ok(true));
                Ok(Vec::new())
            })),
        };
        drop(rec);
    }
}
