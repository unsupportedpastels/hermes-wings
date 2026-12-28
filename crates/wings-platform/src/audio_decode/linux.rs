//! Linux clip decoding through an installed tool: the clip goes in on stdin and 24 kHz mono
//! samples come out on stdout, so nothing touches the disk.

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::time::{Duration, Instant};

use super::{DecodeError, Format, Sink, samples_of};
use crate::audio_out::Pcm;

const RATE: u32 = 24_000;
const POLL: Duration = Duration::from_millis(20);
/// Longest a tool may take for one clip.
const DEADLINE: Duration = Duration::from_secs(60);
const TOOLS: [&str; 3] = ["ffmpeg", "gst-launch-1.0", "mpg123"];

fn find(name: &str, path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|p| {
            let meta = p.metadata();
            meta.is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// Arguments for `tool`, or `None` when it does not read `format`.
fn arguments(tool: &str, format: Format) -> Option<Vec<&'static str>> {
    // Naming the input format keeps a hostile clip from choosing another parser.
    let input = match format {
        Format::Wav => "wav",
        Format::Mp3 => "mp3",
        Format::Ogg => "ogg",
        Format::Flac => "flac",
        Format::Aac => "aac",
        Format::M4a => "mov",
    };
    match tool {
        "ffmpeg" => {
            let mut args = vec!["-nostdin", "-v", "error", "-protocol_whitelist", "pipe"];
            args.extend([
                "-f", input, "-i", "pipe:0", "-vn", "-ac", "1", "-ar", "24000",
            ]);
            args.extend(["-f", "s16le", "pipe:1"]);
            Some(args)
        }
        "gst-launch-1.0" => Some(
            "-q fdsrc fd=0 ! decodebin ! audioconvert ! audioresample ! \
             audio/x-raw,format=S16LE,channels=1,rate=24000 ! fdsink fd=1"
                .split_whitespace()
                .collect(),
        ),
        _ => (format == Format::Mp3).then(|| vec!["-q", "-s", "-m", "-r", "24000", "-"]),
    }
}

/// Kills the tool when it is no longer wanted.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) fn decode(
    bytes: &[u8],
    format: Format,
    path: &OsStr,
    cancel: &AtomicBool,
) -> Result<Pcm, DecodeError> {
    let mut error = DecodeError::NoDecoder;
    for tool in TOOLS {
        let (Some(bin), Some(args)) = (find(tool, path), arguments(tool, format)) else {
            continue;
        };
        let mut command = Command::new(bin);
        command.args(args);
        match run(command, bytes, cancel) {
            Err(DecodeError::Damaged) => error = DecodeError::Damaged,
            out => return out,
        }
    }
    Err(error)
}

fn run(mut command: Command, bytes: &[u8], cancel: &AtomicBool) -> Result<Pcm, DecodeError> {
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    let child = command.stderr(Stdio::null()).spawn();
    let mut child = child.map(Running).map_err(|_| DecodeError::Damaged)?;
    let (stdin, stdout) = (child.0.stdin.take(), child.0.stdout.take());
    let (Some(mut stdin), Some(mut stdout)) = (stdin, stdout) else {
        return Err(DecodeError::Damaged);
    };
    std::thread::scope(|scope| {
        let (tx, rx) = sync_channel::<Vec<u8>>(8);
        // Both threads end when the tool does, which dropping `child` makes sure of.
        scope.spawn(move || {
            let _ = stdin.write_all(bytes);
        });
        scope.spawn(move || {
            let mut block = vec![0; 32 * 1_024];
            while let Ok(n @ 1..) = stdout.read(&mut block) {
                if tx.send(block[..n].to_vec()).is_err() {
                    return;
                }
            }
        });
        let (child, started) = (child, Instant::now());
        let (mut sink, mut odd) = (Sink::at(RATE), Vec::new());
        loop {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            match rx.recv_timeout(POLL) {
                Ok(block) => {
                    odd.extend(block);
                    let whole = odd.len() & !1;
                    if !sink.push(&samples_of(&odd[..whole]), 1) {
                        drop((rx, child));
                        return Err(DecodeError::TooLong);
                    }
                    odd.drain(..whole);
                }
                Err(RecvTimeoutError::Timeout) if started.elapsed() < DEADLINE => {}
                Err(_) => break,
            }
        }
        drop((rx, child));
        if sink.pcm.samples.is_empty() && !cancel.load(Ordering::Acquire) {
            return Err(DecodeError::Damaged);
        }
        Ok(sink.pcm)
    })
}
