//! Linux audio output: raw samples piped to `pw-play`, `paplay` or `aplay`.
//!
//! Wings sets the pace, so the pipe never holds more than a moment of sound and stopping is quick.

use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::speaker::{Device, Feed};
use crate::audio_ref::OUT_RATE;

const PIECE: usize = OUT_RATE as usize / 100;
/// Sound sent ahead of time, to survive a busy moment.
const LEAD: Duration = Duration::from_millis(60);

/// The first player that takes raw samples, with its arguments. An older `pw-play` does not.
pub(super) fn raw_player_in(path: &OsStr, pw_raw: impl Fn(&Path) -> bool) -> Option<Command> {
    let find = |name| super::linux::find_in(path, name);
    let args: (PathBuf, &[&str]) = if let Some(bin) = find("pw-play").filter(|bin| pw_raw(bin)) {
        let args = &[
            "--raw",
            "--format=s16",
            "--rate=48000",
            "--channels=1",
            "--latency=40ms",
            "-",
        ];
        (bin, args)
    } else if let Some(bin) = find("paplay") {
        let args = &[
            "--raw",
            "--format=s16le",
            "--rate=48000",
            "--channels=1",
            "--latency-msec=60",
        ];
        (bin, args)
    } else {
        let args = &[
            "-q",
            "-t",
            "raw",
            "-f",
            "S16_LE",
            "-r",
            "48000",
            "-c",
            "1",
            "--buffer-time=80000",
            "--period-time=20000",
        ];
        (find("aplay")?, args)
    };
    let mut command = Command::new(args.0);
    command.args(args.1);
    Some(command)
}

pub(super) struct Pipe {
    player: Arc<Mutex<Child>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Pipe {
    pub(super) fn spawn(mut command: Command, feed: Arc<Feed>) -> Option<Self> {
        command.stdin(Stdio::piped()).stdout(Stdio::null());
        let mut child = command.stderr(Stdio::null()).spawn().ok()?;
        let input = child.stdin.take();
        let stop = Arc::new(AtomicBool::new(false));
        let mut pipe = Self {
            player: Arc::new(Mutex::new(child)),
            stop: Arc::clone(&stop),
            thread: None,
        };
        let input = input?;
        let thread = std::thread::Builder::new()
            .name("wings-pipe-out".into())
            .spawn(move || {
                let _ = pump(&feed, input, &stop);
            });
        pipe.thread = Some(thread.ok()?);
        Some(pipe)
    }
}

/// Writes 10 ms every 10 ms until `stop`, or until the player is gone.
fn pump(feed: &Feed, mut input: ChildStdin, stop: &AtomicBool) -> std::io::Result<()> {
    let (started, mut sent) = (Instant::now(), 0u32);
    let (mut samples, mut bytes) = ([0i16; PIECE], [0u8; PIECE * 2]);
    while !stop.load(Ordering::Acquire) {
        let due = Duration::from_millis(10) * sent;
        if let Some(early) = due.checked_sub(started.elapsed() + LEAD) {
            std::thread::sleep(early);
        }
        feed.pull(&mut samples);
        for (pair, sample) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(samples) {
            *pair = sample.to_le_bytes();
        }
        input.write_all(&bytes)?;
        sent += 1;
    }
    Ok(())
}

impl Device for Pipe {
    fn open(feed: Arc<Feed>) -> Option<Self> {
        if crate::completion_sound::real_audio_denied() {
            return None;
        }
        Self::spawn(super::linux::raw_player()?, feed)
    }

    fn alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Killing the player also ends a write it never read.
        let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
        let _ = player.kill();
        let _ = player.wait();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_out::AudioSink;
    use crate::audio_out::Pcm;
    use crate::audio_out::speaker::Speaker;
    use crate::audio_out::write_script;
    use std::sync::OnceLock;

    /// A directory with stand-ins for the players in `names`.
    fn players(names: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wings-pipe-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, script) in names {
            write_script(&dir.join(name), script);
        }
        dir
    }

    #[test]
    fn an_old_pipewire_player_is_passed_over() {
        let dir = players(&[("pw-play", ""), ("paplay", ""), ("aplay", "")]);
        let name = |raw: bool| {
            let command = raw_player_in(dir.as_os_str(), |_| raw).unwrap();
            assert!(
                command
                    .get_args()
                    .any(|a| a.to_string_lossy().contains("48000"))
            );
            Path::new(command.get_program())
                .file_name()
                .unwrap()
                .to_owned()
        };
        assert_eq!(
            (name(true), name(false)),
            ("pw-play".into(), "paplay".into())
        );
        std::fs::remove_file(dir.join("paplay")).unwrap();
        assert_eq!(name(false), "aplay");
        std::fs::remove_file(dir.join("aplay")).unwrap();
        assert!(raw_player_in(dir.as_os_str(), |_| false).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    static PLAYER: OnceLock<PathBuf> = OnceLock::new();

    /// The real pipe, with a player that writes what it is given to a file.
    struct ToFile(Pipe);

    impl Device for ToFile {
        fn open(feed: Arc<Feed>) -> Option<Self> {
            Pipe::spawn(Command::new(PLAYER.get()?), feed).map(Self)
        }
        fn alive(&self) -> bool {
            self.0.alive()
        }
    }

    #[test]
    fn samples_reach_the_player_at_the_pace_of_sound_and_stop_with_it() {
        let dir = players(&[("play", "exec cat > \"$0.raw\"")]);
        PLAYER.set(dir.join("play")).unwrap();
        let read = || {
            let bytes = std::fs::read(dir.join("play.raw")).unwrap_or_default();
            let (pairs, _) = bytes.as_chunks::<2>();
            pairs
                .iter()
                .map(|&p| i16::from_le_bytes(p))
                .collect::<Vec<_>>()
        };
        let started = Instant::now();
        let mut speaker = Speaker::new::<ToFile>();
        let samples = vec![7; OUT_RATE as usize * 3 / 10];
        assert!(speaker.play(Pcm {
            sample_rate: OUT_RATE,
            samples: samples.clone(),
        }));
        let heard = || read().into_iter().filter(|&s| s == 7).count();
        while heard() < samples.len() {
            assert!(started.elapsed() < Duration::from_secs(10), "{}", heard());
            std::thread::sleep(Duration::from_millis(10));
        }
        // 300 ms of sound may be at most the lead ahead of the clock.
        assert!(
            started.elapsed() >= Duration::from_millis(200),
            "{:?}",
            started.elapsed()
        );
        let closing = Instant::now();
        drop(speaker);
        assert!(closing.elapsed() < Duration::from_secs(1));
        let len = read().len();
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(read().len(), len);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
