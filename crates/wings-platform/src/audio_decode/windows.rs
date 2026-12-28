//! Windows clip decoding with Media Foundation. Platform-only.
//!
//! Windows N ships without Media Foundation, and linking to it would keep the app from starting
//! there, so its entry points are looked up when the first clip arrives. Ogg itself is read only by
//! an extension that desktop programs do not get, so Opus travels as WebM; Vorbis stays silent.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFByteStream, IMFMediaType, IMFSourceReader, MF_BYTESTREAM_CONTENT_TYPE,
    MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SOURCE_READER_FIRST_AUDIO_STREAM,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MFAudioFormat_PCM, MFMediaType_Audio,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{HRESULT, HSTRING, Interface, PCSTR, PCWSTR, Result as WinResult, s, w};

use super::{DecodeError, Format, Sink, opus_webm};
use crate::audio_out::Pcm;

const SYSTEM32_ONLY: u32 = 0x800;
const MF_VERSION: u32 = 0x0002_0070;
/// No sockets: the clip is already here.
const MFSTARTUP_LITE: u32 = 1;
const STREAM: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

#[link(name = "kernel32")]
// SAFETY: Declarations match the Win32 loader ABI.
unsafe extern "system" {
    fn LoadLibraryExW(name: PCWSTR, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: PCSTR) -> *mut c_void;
}

type Out = *mut *mut c_void;

// SAFETY: the documented signature of `MFStartup`.
type Startup = unsafe extern "system" fn(u32, u32) -> HRESULT;
// SAFETY: the documented signature of `MFShutdown`.
type Shutdown = unsafe extern "system" fn() -> HRESULT;
// SAFETY: the documented signature of `MFCreateMediaType`.
type NewType = unsafe extern "system" fn(Out) -> HRESULT;
// SAFETY: the documented signature of `MFCreateMFByteStreamOnStream`.
type WrapStream = unsafe extern "system" fn(*mut c_void, Out) -> HRESULT;
// SAFETY: the documented signature of `MFCreateSourceReaderFromByteStream`.
type NewReader = unsafe extern "system" fn(*mut c_void, *mut c_void, Out) -> HRESULT;

struct Mf {
    startup: Startup,
    shutdown: Shutdown,
    new_type: NewType,
    wrap_stream: WrapStream,
    new_reader: NewReader,
}

impl Mf {
    fn load() -> Option<Self> {
        // SAFETY: each address is checked before it is given the type documented for its name,
        // and the modules stay loaded for the life of the process.
        unsafe {
            let module = |name| {
                let module = LoadLibraryExW(name, std::ptr::null_mut(), SYSTEM32_ONLY);
                (!module.is_null()).then_some(module)
            };
            let (plat, reader) = (module(w!("mfplat.dll"))?, module(w!("mfreadwrite.dll"))?);
            let get = |module, name| {
                let address = GetProcAddress(module, name);
                (!address.is_null()).then_some(address)
            };
            let wrap = get(plat, s!("MFCreateMFByteStreamOnStream"))?;
            let new_reader = get(reader, s!("MFCreateSourceReaderFromByteStream"))?;
            Some(Self {
                startup: std::mem::transmute::<*mut c_void, Startup>(get(plat, s!("MFStartup"))?),
                shutdown: std::mem::transmute::<*mut c_void, Shutdown>(get(
                    plat,
                    s!("MFShutdown"),
                )?),
                new_type: std::mem::transmute::<*mut c_void, NewType>(get(
                    plat,
                    s!("MFCreateMediaType"),
                )?),
                wrap_stream: std::mem::transmute::<*mut c_void, WrapStream>(wrap),
                new_reader: std::mem::transmute::<*mut c_void, NewReader>(new_reader),
            })
        }
    }
}

/// Runs a function that returns an interface through its last argument.
fn made<T: Interface>(make: impl FnOnce(Out) -> HRESULT) -> WinResult<T> {
    let mut raw = std::ptr::null_mut();
    make(&mut raw).ok()?;
    if raw.is_null() {
        return Err(windows::core::Error::empty());
    }
    // SAFETY: success hands over one reference to a `T`.
    Ok(unsafe { T::from_raw(raw) })
}

pub(super) fn decode(
    bytes: &[u8],
    format: Format,
    cancel: &AtomicBool,
) -> Result<Pcm, DecodeError> {
    let mf = Mf::load().ok_or(DecodeError::Unsupported)?;
    // SAFETY: COM and Media Foundation are each shut down once for a successful start, after
    // `read` has dropped every interface.
    unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let out = if (mf.startup)(MF_VERSION, MFSTARTUP_LITE).is_ok() {
            let out = read(&mf, bytes, format, cancel);
            let _ = (mf.shutdown)();
            out
        } else {
            Err(DecodeError::Unsupported)
        };
        if com {
            CoUninitialize();
        }
        out
    }
}

fn open(mf: &Mf, bytes: &[u8], format: Format) -> WinResult<IMFSourceReader> {
    let webm = (format == Format::Ogg).then(|| opus_webm::from_ogg(bytes));
    let webm = webm.flatten();
    let bytes = webm.as_deref().unwrap_or(bytes);
    let mime = match format {
        Format::Wav => "audio/wav",
        Format::Mp3 => "audio/mpeg",
        Format::Ogg if webm.is_some() => "audio/webm",
        Format::Ogg => "audio/ogg",
        Format::Flac => "audio/flac",
        Format::Aac => "audio/aac",
        Format::M4a => "audio/mp4",
    };
    // SAFETY: every pointer passed on belongs to a live interface or is null where allowed.
    unsafe {
        let memory = SHCreateMemStream(Some(bytes)).ok_or_else(windows::core::Error::empty)?;
        let stream: IMFByteStream = made(|out| (mf.wrap_stream)(memory.as_raw(), out))?;
        // The clip has no name to tell its type by.
        let about: IMFAttributes = stream.cast()?;
        about.SetString(&MF_BYTESTREAM_CONTENT_TYPE, &HSTRING::from(mime))?;
        let reader: IMFSourceReader =
            made(|out| (mf.new_reader)(stream.as_raw(), std::ptr::null_mut(), out))?;
        let wanted: IMFMediaType = made(|out| (mf.new_type)(out))?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        wanted.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        reader.SetCurrentMediaType(STREAM, None, &wanted)?;
        Ok(reader)
    }
}

/// The rate and channel count samples arrive in.
fn shape(reader: &IMFSourceReader) -> Option<(u32, usize)> {
    // SAFETY: `reader` is live.
    let (rate, channels) = unsafe {
        let now = reader.GetCurrentMediaType(STREAM).ok()?;
        let rate = now.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).ok()?;
        (rate, now.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).ok()?)
    };
    let known = (4_000..=192_000).contains(&rate) && (1..=8).contains(&channels);
    known.then_some((rate, channels as usize))
}

fn read(mf: &Mf, bytes: &[u8], format: Format, cancel: &AtomicBool) -> Result<Pcm, DecodeError> {
    let reader = open(mf, bytes, format).map_err(|_| DecodeError::Unsupported)?;
    let (mut rate, mut channels) = shape(&reader).ok_or(DecodeError::Damaged)?;
    let mut sink = Sink::at(rate);
    while !cancel.load(Ordering::Acquire) {
        let (mut flags, mut sample) = (0u32, None);
        // SAFETY: the out pointers are valid for the call.
        let got = unsafe {
            reader.ReadSample(STREAM, 0, None, Some(&mut flags), None, Some(&mut sample))
        };
        let is = |flag: i32| flags & flag as u32 != 0;
        if got.is_err() || is(MF_SOURCE_READERF_ERROR.0) {
            break;
        }
        if is(MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0) {
            // HE-AAC shows its real rate with the first samples.
            let next = shape(&reader).ok_or(DecodeError::Damaged)?;
            if next.0 != rate && !sink.pcm.samples.is_empty() {
                break;
            }
            (rate, channels) = next;
            sink.pcm.sample_rate = rate;
        }
        if let Some(sample) = sample {
            // SAFETY: the buffer stays locked while its `len` bytes are copied.
            let samples = unsafe {
                let buffer = sample.ConvertToContiguousBuffer();
                let buffer = buffer.map_err(|_| DecodeError::Damaged)?;
                let (mut data, mut len) = (std::ptr::null_mut(), 0u32);
                buffer
                    .Lock(&mut data, None, Some(&mut len))
                    .map_err(|_| DecodeError::Damaged)?;
                let samples = super::samples_of(std::slice::from_raw_parts(data, len as usize));
                let _ = buffer.Unlock();
                samples
            };
            if !sink.push(&samples, channels) {
                return Err(DecodeError::TooLong);
            }
        }
        if is(MF_SOURCE_READERF_ENDOFSTREAM.0) {
            break;
        }
    }
    Ok(sink.pcm)
}
