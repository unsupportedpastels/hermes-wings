use super::*;

const MP3: &[u8] = include_bytes!("samples/tone.mp3");
const OGG: &[u8] = include_bytes!("samples/tone.ogg");
#[cfg(any(target_os = "linux", windows))]
const VORBIS: &[u8] = include_bytes!("samples/vorbis.ogg");
const FLAC: &[u8] = include_bytes!("samples/tone.flac");
const AAC: &[u8] = include_bytes!("samples/tone.aac");
const M4A: &[u8] = include_bytes!("samples/tone.m4a");

static GO: AtomicBool = AtomicBool::new(false);

#[cfg(any(target_os = "linux", windows))]
/// The samples are 0.4 s of a 440 Hz tone. Encoders add a little silence around it.
fn assert_tone(pcm: &Pcm, what: &str) {
    let seconds = pcm.samples.len() as f64 / f64::from(pcm.sample_rate);
    assert!((0.38..0.56).contains(&seconds), "{what}: {seconds} s");
    let quarter = pcm.samples.len() / 4;
    let middle = &pcm.samples[quarter..quarter * 3];
    let rises = middle.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
    let hertz = rises as f64 * f64::from(pcm.sample_rate) / middle.len() as f64;
    assert!((425.0..455.0).contains(&hertz), "{what}: {hertz} Hz");
}

fn wav(channels: u16, rate: u32, samples: &[i16]) -> Vec<u8> {
    let mono = Pcm {
        sample_rate: rate,
        samples: samples.to_vec(),
    };
    let mut wav = mono.to_wav();
    wav[22..24].copy_from_slice(&channels.to_le_bytes());
    wav
}

#[test]
fn formats_are_told_by_their_bytes_not_their_label() {
    for (bytes, want) in [
        (MP3, Format::Mp3),
        (&[0xFF, 0xFB, 0x90, 0x64][..], Format::Mp3),
        (OGG, Format::Ogg),
        (FLAC, Format::Flac),
        (AAC, Format::Aac),
        (M4A, Format::M4a),
        (&wav(1, 8_000, &[1])[..], Format::Wav),
    ] {
        assert_eq!(format_of(bytes), Some(want));
    }
    for junk in [&b""[..], b"<html>", b"#EXTM3U\nhttp://x", &[0xFF, 0x00]] {
        assert_eq!(decode(junk, &GO), Err(DecodeError::Unsupported));
    }
    let huge = vec![0; MAX_CLIP_BYTES + 1];
    assert_eq!(decode(&huge, &GO), Err(DecodeError::TooLong));
}

#[test]
fn wav_needs_no_other_tool() {
    let stereo = decode(&wav(2, 16_000, &[100, 300, -50, -150]), &GO).unwrap();
    assert_eq!(
        (stereo.sample_rate, &stereo.samples[..]),
        (16_000, &[200, -100][..])
    );
    // A length left unset by a streaming writer, and an odd chunk in between.
    let mut open = wav(1, 24_000, &[1, 2, 3]);
    open[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
    open.splice(36..36, *b"LIST\x03\0\0\0abc\0");
    assert_eq!(decode(&open, &GO).unwrap().samples, [1, 2, 3]);
    let mut empty = wav(1, 24_000, &[]);
    assert_eq!(decode(&empty, &GO), Err(DecodeError::Damaged));
    empty.truncate(30);
    assert!(read_wav(&empty).is_none());
}

#[test]
fn a_clip_cannot_run_for_ever() {
    let mut sink = Sink::at(100);
    assert!(sink.push(&vec![0; 100 * MAX_CLIP_SECONDS], 1));
    assert!(!sink.push(&[0], 1));
}

#[cfg(target_os = "linux")]
mod linux_tools {
    use super::*;
    use crate::audio_out::write_script;
    use std::ffi::{OsStr, OsString};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    fn ffmpeg_path() -> Option<OsString> {
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path)
            .any(|d| d.join("ffmpeg").is_file())
            .then_some(path)
    }

    /// A directory of scripts standing in for the tools.
    struct Tools(PathBuf);
    impl Tools {
        fn new(scripts: &[(&str, &str)]) -> Self {
            let dir = std::env::temp_dir().join(format!("wings-dec-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            for (name, body) in scripts {
                write_script(&dir.join(name), body);
            }
            Self(dir)
        }
        fn decode(&self, format: Format, cancel: &AtomicBool) -> Result<Pcm, DecodeError> {
            linux::decode(b"clip", format, self.0.as_os_str(), cancel)
        }
    }
    impl Drop for Tools {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn every_format_the_gateway_sends_is_decoded() {
        let Some(path) = ffmpeg_path() else { return };
        for (name, bytes) in [
            ("mp3", MP3),
            ("opus", OGG),
            ("vorbis", VORBIS),
            ("flac", FLAC),
            ("aac", AAC),
        ] {
            let format = format_of(bytes).unwrap();
            assert_tone(&linux::decode(bytes, format, &path, &GO).unwrap(), name);
        }
        let broken = [&MP3[..4], &[0; 400]].concat();
        let out = linux::decode(&broken, Format::Mp3, &path, &GO);
        assert_eq!(out, Err(DecodeError::Damaged));
    }

    #[test]
    fn opus_survives_the_move_to_another_file() {
        let Some(path) = ffmpeg_path() else { return };
        let ffmpeg = std::env::split_paths(&path)
            .map(|d| d.join("ffmpeg"))
            .find(|p| p.is_file())
            .unwrap();
        let moved = [
            ("caf", opus_caf::from_ogg(OGG)),
            ("webm", opus_webm::from_ogg(OGG)),
        ];
        for (kind, moved) in moved {
            let moved = moved.unwrap();
            let file = std::env::temp_dir().join(format!("wings-{}.{kind}", uuid::Uuid::new_v4()));
            std::fs::write(&file, moved).unwrap();
            let out = std::process::Command::new(&ffmpeg)
                .args(["-nostdin", "-v", "error", "-xerror", "-i"])
                .arg(&file)
                .args(["-f", "s16le", "-ac", "1", "-ar", "24000", "pipe:1"])
                .output()
                .unwrap();
            std::fs::remove_file(&file).unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let mut sink = Sink::at(24_000);
            sink.push(&samples_of(&out.stdout), 1);
            assert_tone(&sink.pcm, kind);
        }
        assert!(opus_caf::from_ogg(VORBIS).is_none());
        assert!(opus_webm::from_ogg(VORBIS).is_none());
        for cut in 0..OGG.len() {
            let _ = opus_caf::from_ogg(&OGG[..cut]);
            let _ = opus_webm::from_ogg(&OGG[..cut]);
        }
    }

    #[test]
    fn the_next_tool_is_tried_and_none_is_said_plainly() {
        let none = Tools::new(&[]);
        assert_eq!(none.decode(Format::Mp3, &GO), Err(DecodeError::NoDecoder));
        // mpg123 reads MP3 only.
        let two = Tools::new(&[("ffmpeg", "exit 1"), ("mpg123", "printf 'abcd'")]);
        assert_eq!(two.decode(Format::Mp3, &GO).unwrap().samples.len(), 2);
        assert_eq!(two.decode(Format::Ogg, &GO), Err(DecodeError::Damaged));
        let one = Tools::new(&[("mpg123", "printf 'abcd'")]);
        assert_eq!(one.decode(Format::Ogg, &GO), Err(DecodeError::NoDecoder));
        let relative = linux::decode(b"clip", Format::Mp3, OsStr::new("bin:."), &GO);
        assert_eq!(relative, Err(DecodeError::NoDecoder));
    }

    #[test]
    fn talking_over_a_clip_kills_the_tool_at_once() {
        let slow = Tools::new(&[("ffmpeg", "exec sleep 30")]);
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                cancel.store(true, Ordering::Release);
            });
            assert!(
                slow.decode(Format::Mp3, &cancel)
                    .unwrap()
                    .samples
                    .is_empty()
            );
        });
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}

/// With what every Windows has, extensions from the store left out.
#[cfg(windows)]
#[test]
fn windows_reads_every_format_but_vorbis() {
    for (name, bytes) in [("mp3", MP3), ("opus", OGG), ("flac", FLAC), ("aac", AAC)] {
        assert_tone(&decode(bytes, &GO).unwrap(), name);
    }
    assert_eq!(decode(VORBIS, &GO), Err(DecodeError::Unsupported));
}
