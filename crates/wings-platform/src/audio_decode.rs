//! Turns an encoded voice clip into samples with what the system already has.
//!
//! The gateway normally streams raw samples. A provider it cannot convert is sent as a file
//! instead: MP3, WAV, Ogg (Opus or Vorbis), FLAC or AAC. Its label is a guess from the file name,
//! so the format is read from the bytes.
//! - Every platform: 16-bit WAV is read here.
//! - macOS: AudioToolbox (`audio_decode/macos.rs`), with Opus moved from Ogg to CAF first.
//! - Windows: Media Foundation (`audio_decode/windows.rs`), with Opus moved from Ogg to WebM first.
//! - Linux: `ffmpeg`, `gst-launch-1.0` or `mpg123` (`audio_decode/linux.rs`).

use std::sync::atomic::{AtomicBool, Ordering};

use crate::audio_out::Pcm;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "macos", windows, test))]
mod opus_caf;
#[cfg(any(windows, all(test, target_os = "linux")))]
mod opus_webm;
#[cfg(windows)]
mod windows;

/// Largest clip that is decoded.
pub const MAX_CLIP_BYTES: usize = 24 * 1024 * 1024;
/// Longest sound taken from one clip.
const MAX_CLIP_SECONDS: usize = 10 * 60;

/// Why a clip stays silent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Nothing installed here can read the format, but something could be.
    NoDecoder,
    /// The bytes are no format this system reads.
    Unsupported,
    /// The format is known but the clip is broken or empty.
    Damaged,
    /// The clip is larger than the limits above.
    TooLong,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Wav,
    Mp3,
    Ogg,
    Flac,
    Aac,
    M4a,
}

fn format_of(bytes: &[u8]) -> Option<Format> {
    Some(match bytes {
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'A',
            b'V',
            b'E',
            ..,
        ] => Format::Wav,
        [b'O', b'g', b'g', b'S', ..] => Format::Ogg,
        [b'f', b'L', b'a', b'C', ..] => Format::Flac,
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Format::M4a,
        [b'I', b'D', b'3', ..] => Format::Mp3,
        [0xFF, b, ..] if b & 0xF6 == 0xF0 => Format::Aac,
        [0xFF, b, ..] if b & 0xE0 == 0xE0 && b & 0x06 != 0 => Format::Mp3,
        _ => return None,
    })
}

/// Collects decoded samples up to the length limit.
struct Sink {
    pcm: Pcm,
}

impl Sink {
    /// Adds interleaved samples as mono. False once the clip is too long.
    fn push(&mut self, samples: &[i16], channels: usize) -> bool {
        let limit = self.pcm.sample_rate as usize * MAX_CLIP_SECONDS;
        if channels <= 1 {
            self.pcm.samples.extend_from_slice(samples);
        } else {
            let mono = samples.chunks_exact(channels).map(|frame| {
                let sum: i32 = frame.iter().map(|&s| i32::from(s)).sum();
                (sum / channels as i32) as i16
            });
            self.pcm.samples.extend(mono);
        }
        self.pcm.samples.len() <= limit
    }

    fn at(sample_rate: u32) -> Self {
        let samples = Vec::new();
        Self {
            pcm: Pcm {
                sample_rate,
                samples,
            },
        }
    }
}

fn samples_of(bytes: &[u8]) -> Vec<i16> {
    let (pairs, _) = bytes.as_chunks::<2>();
    pairs.iter().map(|&p| i16::from_le_bytes(p)).collect()
}

/// Reads a 16-bit PCM WAV. `None` when it holds something else.
fn read_wav(bytes: &[u8]) -> Option<Result<Pcm, DecodeError>> {
    let word = |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let long = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let (mut at, mut format) = (12, None);
    while let (Some(id), Some(size)) = (bytes.get(at..at + 4), long(at + 4)) {
        let body = at + 8;
        if id == b"fmt " {
            let kind = word(body)?;
            // 0xFFFE names the real kind in its extension.
            let kind = if kind == 0xFFFE {
                word(body + 24)?
            } else {
                kind
            };
            let (channels, rate, bits) = (word(body + 2)?, long(body + 4)?, word(body + 14)?);
            let known = kind == 1 && bits == 16 && (1..=8).contains(&channels);
            if !known || !(4_000..=192_000).contains(&rate) {
                return None;
            }
            format = Some((usize::from(channels), rate));
        } else if id == b"data" {
            let (channels, rate) = format?;
            // A streamed WAV leaves its length unset, so the data runs to the end.
            let end = body.saturating_add(size as usize).min(bytes.len());
            let mut sink = Sink::at(rate);
            let whole = sink.push(&samples_of(&bytes[body..end]), channels);
            return Some(if whole {
                Ok(sink.pcm)
            } else {
                Err(DecodeError::TooLong)
            });
        }
        at = body
            .checked_add(size as usize)?
            .checked_add(size as usize & 1)?;
    }
    None
}

/// Decodes `bytes` to mono samples. Blocks; `cancel` ends it early with what there is.
pub fn decode(bytes: &[u8], cancel: &AtomicBool) -> Result<Pcm, DecodeError> {
    if bytes.len() > MAX_CLIP_BYTES {
        return Err(DecodeError::TooLong);
    }
    let format = format_of(bytes).ok_or(DecodeError::Unsupported)?;
    let plain = (format == Format::Wav).then(|| read_wav(bytes)).flatten();
    let pcm = match plain {
        Some(pcm) => pcm?,
        None => system_decode(bytes, format, cancel)?,
    };
    if pcm.samples.is_empty() && !cancel.load(Ordering::Acquire) {
        return Err(DecodeError::Damaged);
    }
    Ok(pcm)
}

fn system_decode(bytes: &[u8], format: Format, cancel: &AtomicBool) -> Result<Pcm, DecodeError> {
    #[cfg(target_os = "linux")]
    {
        let path = std::env::var_os("PATH").ok_or(DecodeError::NoDecoder)?;
        linux::decode(bytes, format, &path, cancel)
    }
    #[cfg(target_os = "macos")]
    {
        macos::decode(bytes, format, cancel)
    }
    #[cfg(windows)]
    {
        windows::decode(bytes, format, cancel)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (bytes, format, cancel);
        Err(DecodeError::Unsupported)
    }
}

#[cfg(test)]
#[path = "audio_decode/tests.rs"]
mod tests;
