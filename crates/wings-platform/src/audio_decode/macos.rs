//! macOS clip decoding with AudioToolbox, reading the clip from memory. Platform-only.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{DecodeError, Format, Sink, opus_caf};
use crate::audio_out::Pcm;

type OSStatus = i32;
type AudioFileRef = *mut c_void;
type ExtAudioFileRef = *mut c_void;
type ReadProc = extern "C" fn(*mut c_void, i64, u32, *mut c_void, *mut u32) -> OSStatus;
type SizeProc = extern "C" fn(*mut c_void) -> i64;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct StreamFormat {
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

/// An `AudioBufferList` with its one buffer.
#[repr(C)]
struct OneBuffer {
    count: u32,
    channels: u32,
    byte_size: u32,
    data: *mut c_void,
}

const LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
const SIGNED_PACKED: u32 = (1 << 2) | (1 << 3);
const FILE_FORMAT: u32 = u32::from_be_bytes(*b"ffmt");
const CLIENT_FORMAT: u32 = u32::from_be_bytes(*b"cfmt");
const FRAMES: usize = 8_192;

#[link(name = "AudioToolbox", kind = "framework")]
// SAFETY: Declarations match the AudioFile and ExtendedAudioFile C API.
unsafe extern "C" {
    fn AudioFileOpenWithCallbacks(
        client: *mut c_void,
        read: ReadProc,
        write: *const c_void,
        size: SizeProc,
        set_size: *const c_void,
        type_hint: u32,
        out: *mut AudioFileRef,
    ) -> OSStatus;
    fn AudioFileClose(file: AudioFileRef) -> OSStatus;
    fn ExtAudioFileWrapAudioFileID(
        file: AudioFileRef,
        for_writing: u8,
        out: *mut ExtAudioFileRef,
    ) -> OSStatus;
    fn ExtAudioFileDispose(file: ExtAudioFileRef) -> OSStatus;
    fn ExtAudioFileGetProperty(
        file: ExtAudioFileRef,
        id: u32,
        size: *mut u32,
        out: *mut c_void,
    ) -> OSStatus;
    fn ExtAudioFileSetProperty(
        file: ExtAudioFileRef,
        id: u32,
        size: u32,
        value: *const c_void,
    ) -> OSStatus;
    fn ExtAudioFileRead(
        file: ExtAudioFileRef,
        frames: *mut u32,
        buffers: *mut OneBuffer,
    ) -> OSStatus;
}

extern "C" fn read_clip(
    client: *mut c_void,
    at: i64,
    want: u32,
    into: *mut c_void,
    got: *mut u32,
) -> OSStatus {
    // SAFETY: `client` is the clip `open` was given, which outlives the file.
    let clip = unsafe { *client.cast::<&[u8]>() };
    let from = usize::try_from(at).unwrap_or(usize::MAX).min(clip.len());
    let len = (want as usize).min(clip.len() - from);
    // SAFETY: AudioToolbox provides `want` writable bytes at `into` and a valid `got`.
    unsafe {
        std::ptr::copy_nonoverlapping(clip[from..].as_ptr(), into.cast::<u8>(), len);
        *got = len as u32;
    }
    0
}

extern "C" fn clip_size(client: *mut c_void) -> i64 {
    // SAFETY: as in `read_clip`.
    let clip = unsafe { *client.cast::<&[u8]>() };
    clip.len() as i64
}

/// Both file handles, closed in the order AudioToolbox needs.
struct Open {
    file: AudioFileRef,
    reader: ExtAudioFileRef,
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: each handle came from AudioToolbox and is closed once.
        unsafe {
            if !self.reader.is_null() {
                ExtAudioFileDispose(self.reader);
            }
            AudioFileClose(self.file);
        }
    }
}

/// Opens the clip `source` points at, which must outlive the result.
fn open(source: &mut &[u8], hint: u32) -> Option<Open> {
    let mut open = Open {
        file: std::ptr::null_mut(),
        reader: std::ptr::null_mut(),
    };
    // SAFETY: the callbacks match their types and only read `source`.
    let status = unsafe {
        AudioFileOpenWithCallbacks(
            std::ptr::from_mut(source).cast(),
            read_clip,
            std::ptr::null(),
            clip_size,
            std::ptr::null(),
            hint,
            &mut open.file,
        )
    };
    if status != 0 || open.file.is_null() {
        // Nothing was opened, so nothing may be closed.
        std::mem::forget(open);
        return None;
    }
    // SAFETY: `open.file` is a live file.
    let status = unsafe { ExtAudioFileWrapAudioFileID(open.file, 0, &mut open.reader) };
    (status == 0 && !open.reader.is_null()).then_some(open)
}

pub(super) fn decode(
    bytes: &[u8],
    format: Format,
    cancel: &AtomicBool,
) -> Result<Pcm, DecodeError> {
    let caf = (format == Format::Ogg).then(|| opus_caf::from_ogg(bytes));
    // Ogg holding anything but Opus has no reader here.
    let caf = caf.map(|c| c.ok_or(DecodeError::Unsupported)).transpose()?;
    let mut source = caf.as_deref().unwrap_or(bytes);
    let hint = u32::from_be_bytes(match format {
        Format::Wav => *b"WAVE",
        Format::Mp3 => *b"MPG3",
        Format::Ogg => *b"caff",
        Format::Flac => *b"flac",
        Format::Aac => *b"adts",
        Format::M4a => *b"m4af",
    });
    let open = open(&mut source, hint).ok_or(DecodeError::Damaged)?;
    let mut found = StreamFormat::default();
    let mut size = size_of::<StreamFormat>() as u32;
    // SAFETY: `found` is a stream format of `size` bytes.
    let status = unsafe {
        let out = std::ptr::from_mut(&mut found).cast();
        ExtAudioFileGetProperty(open.reader, FILE_FORMAT, &mut size, out)
    };
    let channels = found.channels_per_frame;
    let rate_ok = (4_000.0..=192_000.0).contains(&found.sample_rate);
    if status != 0 || !rate_ok || !(1..=8).contains(&channels) {
        return Err(DecodeError::Damaged);
    }
    let wanted = StreamFormat {
        sample_rate: found.sample_rate,
        format_id: LINEAR_PCM,
        format_flags: SIGNED_PACKED,
        bytes_per_packet: 2 * channels,
        frames_per_packet: 1,
        bytes_per_frame: 2 * channels,
        channels_per_frame: channels,
        bits_per_channel: 16,
        reserved: 0,
    };
    // SAFETY: `wanted` is a valid stream format of `size` bytes.
    let status = unsafe {
        let value = std::ptr::from_ref(&wanted).cast();
        ExtAudioFileSetProperty(open.reader, CLIENT_FORMAT, size, value)
    };
    if status != 0 {
        return Err(DecodeError::Unsupported);
    }
    let mut sink = Sink::at(found.sample_rate as u32);
    let mut block = vec![0i16; FRAMES * channels as usize];
    while !cancel.load(Ordering::Acquire) {
        let mut frames = FRAMES as u32;
        let mut buffer = OneBuffer {
            count: 1,
            channels,
            byte_size: (block.len() * 2) as u32,
            data: block.as_mut_ptr().cast(),
        };
        // SAFETY: `buffer` describes `block`, which holds `frames` frames.
        let status = unsafe { ExtAudioFileRead(open.reader, &mut frames, &mut buffer) };
        if status != 0 && sink.pcm.samples.is_empty() {
            return Err(DecodeError::Damaged);
        }
        if status != 0 || frames == 0 {
            break;
        }
        let used = (frames as usize * channels as usize).min(block.len());
        if !sink.push(&block[..used], channels as usize) {
            return Err(DecodeError::TooLong);
        }
    }
    Ok(sink.pcm)
}
