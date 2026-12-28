//! macOS audio output: an AudioToolbox `AudioQueue` whose callback refills a few small buffers.
//! It follows the default output device by itself. Platform-only: compiled on macOS.

use std::ffi::c_void;
use std::sync::Arc;

use super::speaker::{Device, Feed};
use crate::audio_ref::OUT_RATE;

type OSStatus = i32;
type AudioQueueRef = *mut c_void;
type AudioQueueBufferRef = *mut AudioQueueBuffer;
type OutputCallback = extern "C" fn(*mut c_void, AudioQueueRef, AudioQueueBufferRef);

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

const LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
const SIGNED_PACKED: u32 = (1 << 2) | (1 << 3);
/// Four buffers of 20 ms.
const BUFFERS: usize = 4;
const BUFFER_BYTES: u32 = OUT_RATE / 50 * 2;

#[link(name = "AudioToolbox", kind = "framework")]
// SAFETY: Declarations match the standard macOS AudioToolbox AudioQueue C ABI.
unsafe extern "C" {
    fn AudioQueueNewOutput(
        format: *const AudioStreamBasicDescription,
        callback: OutputCallback,
        user_data: *mut c_void,
        callback_run_loop: *const c_void,
        callback_run_loop_mode: *const c_void,
        flags: u32,
        out_aq: *mut AudioQueueRef,
    ) -> OSStatus;
    fn AudioQueueAllocateBuffer(
        aq: AudioQueueRef,
        byte_size: u32,
        out_buffer: *mut AudioQueueBufferRef,
    ) -> OSStatus;
    fn AudioQueueEnqueueBuffer(
        aq: AudioQueueRef,
        buffer: AudioQueueBufferRef,
        num_packet_descs: u32,
        packet_descs: *const c_void,
    ) -> OSStatus;
    fn AudioQueueStart(aq: AudioQueueRef, start_time: *const c_void) -> OSStatus;
    fn AudioQueueDispose(aq: AudioQueueRef, immediate: u8) -> OSStatus;
}

/// Fills a buffer that was played and queues it again. Runs on the queue's audio thread.
extern "C" fn refill(user: *mut c_void, aq: AudioQueueRef, buffer: AudioQueueBufferRef) {
    if user.is_null() || buffer.is_null() {
        return;
    }
    // SAFETY: `user` is the `Feed` kept alive by `Queue` until the queue is disposed. The buffer
    // belongs to this callback until it is queued, and AudioQueue memory is aligned for samples.
    unsafe {
        let feed = &*user.cast::<Feed>();
        let samples = ((*buffer).audio_data_bytes_capacity / 2) as usize;
        let data = (*buffer).audio_data.cast::<i16>();
        if data.is_null() {
            return;
        }
        feed.pull(std::slice::from_raw_parts_mut(data, samples));
        (*buffer).audio_data_byte_size = samples as u32 * 2;
        // This fails while the queue is being closed, which is fine.
        AudioQueueEnqueueBuffer(aq, buffer, 0, std::ptr::null());
    }
}

pub(super) struct Queue {
    aq: AudioQueueRef,
    /// The callback's share of the feed.
    feed: *const Feed,
}

impl Device for Queue {
    fn open(feed: Arc<Feed>) -> Option<Self> {
        if crate::completion_sound::real_audio_denied() {
            return None;
        }
        let format = AudioStreamBasicDescription {
            sample_rate: f64::from(OUT_RATE),
            format_id: LINEAR_PCM,
            format_flags: SIGNED_PACKED,
            bytes_per_packet: 2,
            frames_per_packet: 1,
            bytes_per_frame: 2,
            channels_per_frame: 1,
            bits_per_channel: 16,
            reserved: 0,
        };
        let null = std::ptr::null();
        let mut queue = Self {
            aq: std::ptr::null_mut(),
            feed: Arc::into_raw(feed),
        };
        let user = queue.feed.cast_mut().cast();
        let out = &mut queue.aq;
        // SAFETY: `format` is valid; no run loop means the queue's own thread. `user` outlives the
        // queue, because `Drop` disposes the queue first.
        let status = unsafe { AudioQueueNewOutput(&format, refill, user, null, null, 0, out) };
        if status != 0 || queue.aq.is_null() {
            return None;
        }
        for _ in 0..BUFFERS {
            let mut buffer = std::ptr::null_mut();
            // SAFETY: `aq` is live.
            let status = unsafe { AudioQueueAllocateBuffer(queue.aq, BUFFER_BYTES, &mut buffer) };
            if status != 0 || buffer.is_null() {
                return None;
            }
            refill(user, queue.aq, buffer);
        }
        // SAFETY: `aq` is live and has its buffers.
        let status = unsafe { AudioQueueStart(queue.aq, null) };
        (status == 0).then_some(queue)
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        // SAFETY: `aq` came from `AudioQueueNewOutput`. Disposing it at once ends its callbacks
        // before returning; if that fails, the feed is leaked rather than freed under them.
        unsafe {
            if self.aq.is_null() || AudioQueueDispose(self.aq, 1) == 0 {
                drop(Arc::from_raw(self.feed));
            }
        }
    }
}
