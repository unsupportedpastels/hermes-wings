//! macOS audio input via Apple AudioToolbox `AudioQueueNewInput` (zero extra crates).
//!
//! Captures 16 kHz mono s16le PCM capped at [`MAX_SAMPLES`]. `Drop` stops and disposes
//! the queue synchronously before reclaiming the callback context.

use std::ffi::c_void;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::{mem, ptr};

use super::{
    AudioInError, MAX_SAMPLES, StreamFrameSink, VOICE_CHANNELS, VOICE_SAMPLE_RATE_HZ,
    VOICE_STREAM_FRAME_SAMPLES, real_audio_in_denied,
};

type OSStatus = i32;
type QueueRef = *mut c_void;
type BufRef = *mut AudioQueueBuffer;

const K_LPCM: u32 = u32::from_be_bytes(*b"lpcm");
const K_PCM_SIGNED_PACKED: u32 = (1 << 2) | (1 << 3);
const NUM_BUFFERS: usize = 8;
const BUFFER_BYTES: u32 = (VOICE_SAMPLE_RATE_HZ / 20) * (VOICE_CHANNELS as u32) * 2;
const STREAM_BUFFER_BYTES: u32 = (VOICE_STREAM_FRAME_SAMPLES as u32) * (VOICE_CHANNELS as u32) * 2;
/// 10 ms, for sound that is cleaned and answered while it is captured.
const LIVE_BUFFER_BYTES: u32 = VOICE_SAMPLE_RATE_HZ / 100 * 2;
// `MacTypes.h`: `typedef unsigned char Boolean;` (`1` = `true`).
const BOOLEAN_TRUE: u8 = 1;

#[repr(C)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct AudioQueueBuffer {
    audio_data_bytes_capacity: u32,
    audio_data: *mut c_void,
    audio_data_byte_size: u32,
    user_data: *mut c_void,
    packet_description_capacity: u32,
    packet_descriptions: *mut c_void,
    packet_description_count: u32,
}

type InputCb = extern "C" fn(*mut c_void, QueueRef, BufRef, *const c_void, u32, *const c_void);

#[link(name = "AudioToolbox", kind = "framework")]
// SAFETY: Declarations match the macOS AudioToolbox AudioQueue C ABI.
unsafe extern "C" {
    fn AudioQueueNewInput(
        fmt: *const AudioStreamBasicDescription,
        cb: InputCb,
        user: *mut c_void,
        run_loop: *const c_void,
        mode: *const c_void,
        flags: u32,
        out_aq: *mut QueueRef,
    ) -> OSStatus;
    fn AudioQueueAllocateBuffer(aq: QueueRef, size: u32, out: *mut BufRef) -> OSStatus;
    fn AudioQueueEnqueueBuffer(aq: QueueRef, buf: BufRef, n: u32, d: *const c_void) -> OSStatus;
    fn AudioQueueStart(aq: QueueRef, start_time: *const c_void) -> OSStatus;
    fn AudioQueueStop(aq: QueueRef, immediate: u8) -> OSStatus;
    fn AudioQueueDispose(aq: QueueRef, immediate: u8) -> OSStatus;
}

enum CaptureTarget {
    Buffered(Vec<i16>),
    Stream(StreamFrameSink),
}

struct Shared {
    target: Mutex<CaptureTarget>,
    stopping: AtomicBool,
}

fn map_status(status: OSStatus) -> AudioInError {
    match status {
        -66681 | -54 => AudioInError::Denied,
        // `-66680` is `kAudioQueueErr_InvalidDevice`.
        -66680 | 0 => AudioInError::Unavailable,
        code => AudioInError::Backend(code),
    }
}

extern "C" fn input_callback(
    user: *mut c_void,
    aq: QueueRef,
    buffer: BufRef,
    _start: *const c_void,
    _num_packets: u32,
    _descs: *const c_void,
) {
    if user.is_null() || aq.is_null() || buffer.is_null() {
        return;
    }
    // SAFETY: `user` is `Shared` from `Box::into_raw`, valid until `AudioQueueDispose` returns.
    let shared = unsafe { &*user.cast::<Shared>() };
    // Buffered mode still captures trailing samples when `stopping` is set; streaming stops
    // emitting immediately and both modes skip re-enqueueing below.
    // SAFETY: `buffer` is non-null and owned by this callback until re-enqueued below.
    let (data_ptr, byte_len) = unsafe {
        let buf = &*buffer;
        let clamped = buf.audio_data_byte_size.min(buf.audio_data_bytes_capacity) as usize;
        (buf.audio_data.cast::<u8>(), clamped & !1)
    };
    let mut stop_now = false;
    if byte_len > 0 && !data_ptr.is_null() {
        // SAFETY: AudioQueue guarantees `data_ptr` is readable for `byte_len` bytes in callback.
        let bytes = unsafe { std::slice::from_raw_parts(data_ptr, byte_len) };
        // Nothing else takes this lock while the queue runs, so an audio thread never waits.
        if let Ok(mut target) = shared.target.try_lock() {
            match &mut *target {
                CaptureTarget::Buffered(samples) => {
                    let take = (byte_len / 2).min(MAX_SAMPLES.saturating_sub(samples.len()));
                    samples.extend(
                        bytes[..take * 2]
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .copied()
                            .map(i16::from_le_bytes),
                    );
                    stop_now = samples.len() >= MAX_SAMPLES;
                }
                CaptureTarget::Stream(sink) => {
                    stop_now =
                        shared.stopping.load(Ordering::Acquire) || !sink.push_s16le_bytes(bytes);
                }
            }
        }
    }
    if stop_now {
        shared.stopping.store(true, Ordering::Release);
    } else if !shared.stopping.load(Ordering::Acquire) {
        // SAFETY: `aq` and `buffer` stay valid until this callback returns.
        let enq = unsafe { AudioQueueEnqueueBuffer(aq, buffer, 0, ptr::null()) };
        if enq != 0
            && !shared.stopping.load(Ordering::Acquire)
            && let Ok(mut target) = shared.target.try_lock()
            && let CaptureTarget::Stream(sink) = &mut *target
        {
            shared.stopping.store(true, Ordering::Release);
            sink.send_error(map_status(enq));
        }
    }
}

pub(super) struct Recorder {
    aq: QueueRef,
    shared: *mut Shared,
}

// SAFETY: Null-run-loop AudioQueues may be stopped/disposed from any thread; `Shared` is `Sync`.
unsafe impl Send for Recorder {}

pub(super) struct Stream {
    inner: Recorder,
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.inner.teardown();
    }
}

pub(super) fn is_supported() -> bool {
    true
}

fn start_queue(target: CaptureTarget, buffer_bytes: u32) -> Result<Recorder, AudioInError> {
    if real_audio_in_denied() {
        return Err(AudioInError::Denied);
    }
    let bpf = u32::from(VOICE_CHANNELS) * 2;
    let fmt = AudioStreamBasicDescription {
        sample_rate: f64::from(VOICE_SAMPLE_RATE_HZ),
        format_id: K_LPCM,
        format_flags: K_PCM_SIGNED_PACKED,
        bytes_per_packet: bpf,
        frames_per_packet: 1,
        bytes_per_frame: bpf,
        channels_per_frame: u32::from(VOICE_CHANNELS),
        bits_per_channel: 16,
        reserved: 0,
    };
    let shared = Box::into_raw(Box::new(Shared {
        target: Mutex::new(target),
        stopping: AtomicBool::new(false),
    }));
    let mut aq: QueueRef = ptr::null_mut();
    let null: *const c_void = ptr::null();
    let ud: *mut c_void = shared.cast();
    // SAFETY: `fmt` is a valid ASBD; `shared` lives until `teardown` or the error branch below.
    let rc = unsafe { AudioQueueNewInput(&fmt, input_callback, ud, null, null, 0, &mut aq) };
    if rc != 0 || aq.is_null() {
        // SAFETY: `AudioQueueNewInput` failed, so no callback can reference `shared`.
        unsafe { drop(Box::from_raw(shared)) };
        return Err(map_status(rc));
    }
    let recorder = Recorder { aq, shared };
    for _ in 0..NUM_BUFFERS {
        let mut buf: BufRef = ptr::null_mut();
        // SAFETY: `recorder.aq` is a live queue owned by `recorder`.
        let alloc = unsafe { AudioQueueAllocateBuffer(recorder.aq, buffer_bytes, &mut buf) };
        if alloc != 0 || buf.is_null() {
            return Err(map_status(alloc));
        }
        // SAFETY: `buf` was allocated on `recorder.aq` above.
        let enq = unsafe { AudioQueueEnqueueBuffer(recorder.aq, buf, 0, null) };
        if enq != 0 {
            return Err(map_status(enq));
        }
    }
    // SAFETY: `recorder.aq` is live with all buffers allocated and enqueued.
    let started = unsafe { AudioQueueStart(recorder.aq, null) };
    if started != 0 {
        return Err(map_status(started));
    }
    Ok(recorder)
}

pub(super) fn start() -> Result<Recorder, AudioInError> {
    if real_audio_in_denied() {
        return Err(AudioInError::Denied);
    }
    let initial = Vec::with_capacity(VOICE_SAMPLE_RATE_HZ as usize * 4);
    start_queue(CaptureTarget::Buffered(initial), BUFFER_BYTES)
}

pub(super) fn start_stream(sink: StreamFrameSink) -> Result<Stream, AudioInError> {
    let bytes = if sink.is_live() {
        LIVE_BUFFER_BYTES
    } else {
        STREAM_BUFFER_BYTES
    };
    start_queue(CaptureTarget::Stream(sink), bytes).map(|inner| Stream { inner })
}

impl Recorder {
    fn teardown(&mut self) -> Vec<i16> {
        let raw = mem::replace(&mut self.shared, ptr::null_mut());
        if raw.is_null() {
            return Vec::new();
        }
        // SAFETY: `raw` is non-null from `Box::into_raw`, kept alive until reclaimed or leaked below.
        unsafe { (*raw).stopping.store(true, Ordering::Release) };
        let disposed = if !self.aq.is_null() {
            let aq = mem::replace(&mut self.aq, ptr::null_mut());
            // SAFETY: `aq` is owned by `self` and cleared above so stop/dispose runs at most once.
            unsafe {
                let _ = AudioQueueStop(aq, BOOLEAN_TRUE);
                AudioQueueDispose(aq, BOOLEAN_TRUE) == 0
            }
        } else {
            true
        };
        if !disposed {
            // Leak `raw` so any still-pending AudioQueue callback cannot use-after-free.
            return Vec::new();
        }
        // SAFETY: `AudioQueueDispose(aq, BOOLEAN_TRUE) == 0` (or `aq` was null), so no callback can reference `raw`.
        let boxed = unsafe { Box::from_raw(raw) };
        match boxed.target.into_inner().unwrap_or_else(|e| e.into_inner()) {
            CaptureTarget::Buffered(samples) => samples,
            CaptureTarget::Stream(_) => Vec::new(),
        }
    }

    pub(super) fn stop(mut self) -> Result<Vec<i16>, AudioInError> {
        Ok(self.teardown())
    }

    pub(super) fn cancel(mut self) {
        let _ = self.teardown();
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.teardown();
    }
}
