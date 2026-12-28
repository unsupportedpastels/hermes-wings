//! Finds the Linux audio players, and the fallback for a `pw-play` that takes no raw samples: each
//! buffer is written to a WAV in the temp dir and played by the first player on PATH, one at a
//! time on a worker thread. `stop()` kills the running player and drops the queue.
use super::Pcm;
use super::worker::{Blocking, Worker};
use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const PLAYERS: [&str; 3] = ["pw-play", "paplay", "aplay"];

pub(super) fn find_in(path: &OsStr, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

fn find_player_in(path: &OsStr) -> Option<PathBuf> {
    PLAYERS.iter().find_map(|name| find_in(path, name))
}

/// The player that takes raw samples, if one is installed.
pub(super) fn raw_player() -> Option<Command> {
    let path = std::env::var_os("PATH")?;
    super::pipe::raw_player_in(&path, crate::audio_in::pipewire_takes_raw)
}

#[cfg(not(test))]
fn player() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    find_player_in(&path)
}

#[cfg(not(test))]
pub(super) fn available() -> bool {
    player().is_some()
}

fn is_safe_temp_path(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    path.is_absolute() && !bytes.is_empty() && !bytes.starts_with(b"-") && !bytes.contains(&b'\0')
}

fn player_command(bin: &Path, file: &Path) -> Option<Command> {
    if !is_safe_temp_path(file) {
        return None;
    }
    let mut cmd = Command::new(bin);
    cmd.arg(file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Some(cmd)
}

fn write_temp_wav_in(dir: &Path, wav: &[u8]) -> std::io::Result<PathBuf> {
    if !is_safe_temp_path(dir) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "temp directory must be absolute and must not start with '-'",
        ));
    }
    let file = dir.join(format!(
        "hermes-wings-audio-{}-{}.wav",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let mut handle = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&file)?;
    if let Err(err) = handle.write_all(wav) {
        drop(handle);
        let _ = std::fs::remove_file(&file);
        return Err(err);
    }
    Ok(file)
}

fn store_if_current<T>(
    slot: &Mutex<Option<T>>,
    item: T,
    generation: &AtomicU64,
    gen_at_queue: u64,
) -> Option<T> {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if generation.load(Ordering::SeqCst) != gen_at_queue {
        return Some(item);
    }
    *guard = Some(item);
    None
}

struct Player {
    child: Mutex<Option<Child>>,
}

impl Blocking for Player {
    fn play_blocking(&self, pcm: &Pcm, generation: &AtomicU64, gen_at_queue: u64) {
        #[cfg(test)]
        {
            let _ = (pcm, generation, gen_at_queue);
            panic!("real audio player reached in a test; use RecordingSink");
        }
        #[cfg(not(test))]
        {
            if crate::real_web_view_denied()
                || crate::completion_sound::real_audio_denied()
                || generation.load(Ordering::SeqCst) != gen_at_queue
            {
                return;
            }
            let Some(bin) = player() else {
                return;
            };
            let dir = std::env::temp_dir();
            if !is_safe_temp_path(&dir) {
                return;
            }
            let Ok(file) = write_temp_wav_in(&dir, &pcm.to_wav()) else {
                return;
            };
            let Some(mut cmd) = player_command(&bin, &file) else {
                let _ = std::fs::remove_file(&file);
                return;
            };
            if generation.load(Ordering::SeqCst) == gen_at_queue
                && let Ok(child) = cmd.spawn()
            {
                if let Some(mut stale) =
                    store_if_current(&self.child, child, generation, gen_at_queue)
                {
                    let _ = stale.kill();
                    let _ = stale.wait();
                } else {
                    // Poll so `interrupt` can take and kill the child meanwhile.
                    loop {
                        let mut slot = self.child.lock().unwrap_or_else(|e| e.into_inner());
                        let Some(c) = slot.as_mut() else { break };
                        match c.try_wait() {
                            Ok(None) => {}
                            _ => {
                                slot.take();
                                break;
                            }
                        }
                        drop(slot);
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                }
            }
            let _ = std::fs::remove_file(&file);
        }
    }

    fn interrupt(&self) {
        if let Some(mut child) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub(super) struct PlayerSink {
    worker: Worker<Player>,
}

impl PlayerSink {
    pub(super) fn new() -> Self {
        Self {
            worker: Worker::new(Player {
                child: Mutex::new(None),
            }),
        }
    }
}

impl super::AudioSink for PlayerSink {
    fn play(&mut self, pcm: Pcm) -> bool {
        #[cfg(test)]
        {
            let _ = pcm;
            panic!("real audio sink reached in a test; use RecordingSink");
        }
        #[cfg(not(test))]
        {
            self.worker.queue(pcm)
        }
    }

    fn stop(&mut self) {
        self.worker.stop();
    }

    fn gapless(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::Arc;

    #[test]
    fn temp_wav_is_owner_only_unique_and_avoids_predictable_symlink() {
        let dir = std::env::temp_dir().join(format!("wings-wav-sec-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim.txt");
        fs::write(&victim, "keep").unwrap();
        let predictable = dir.join(format!("hermes-wings-audio-{}-0.wav", std::process::id()));
        std::os::unix::fs::symlink(&victim, &predictable).unwrap();

        let a = write_temp_wav_in(&dir, b"RIFF1").unwrap();
        let b = write_temp_wav_in(&dir, b"RIFF2").unwrap();
        assert_ne!(a, b);
        assert_ne!(a, predictable);
        assert_eq!(fs::read(&a).unwrap(), b"RIFF1");
        assert_eq!(
            fs::symlink_metadata(&a).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_player_skips_relative_dirs_nonexec_files_and_directories() {
        let root = std::env::temp_dir().join(format!("wings-ao-path-{}", uuid::Uuid::new_v4()));
        let nonexec_dir = root.join("nonexec");
        let subdir_trap = root.join("trap");
        let exec_dir = root.join("exec");
        let sym_dir = root.join("sym");
        for d in [&nonexec_dir, &subdir_trap, &exec_dir, &sym_dir] {
            fs::create_dir_all(d).unwrap();
        }
        let nonexec = nonexec_dir.join("pw-play");
        fs::write(&nonexec, b"nope").unwrap();
        fs::set_permissions(&nonexec, fs::Permissions::from_mode(0o644)).unwrap();

        let dir_named_pw = subdir_trap.join("pw-play");
        fs::create_dir(&dir_named_pw).unwrap();
        fs::set_permissions(&dir_named_pw, fs::Permissions::from_mode(0o755)).unwrap();

        let paplay = exec_dir.join("paplay");
        fs::write(&paplay, b"ok").unwrap();
        fs::set_permissions(&paplay, fs::Permissions::from_mode(0o111)).unwrap();

        let aplay = exec_dir.join("aplay");
        fs::write(&aplay, b"ok").unwrap();
        fs::set_permissions(&aplay, fs::Permissions::from_mode(0o755)).unwrap();

        let joined = std::env::join_paths([
            PathBuf::new(),
            PathBuf::from("."),
            PathBuf::from("relative/bin"),
            nonexec_dir.clone(),
            subdir_trap.clone(),
            exec_dir.clone(),
        ])
        .unwrap();
        // Non-executable pw-play and directory pw-play are skipped in favor of executable paplay.
        assert_eq!(find_player_in(&joined), Some(paplay));

        // Symlink to an executable file (as PipeWire ships `pw-play -> pw-cat`) is accepted.
        let pw_cat = root.join("pw-cat");
        fs::write(&pw_cat, b"ok").unwrap();
        fs::set_permissions(&pw_cat, fs::Permissions::from_mode(0o755)).unwrap();
        let pw_link = sym_dir.join("pw-play");
        std::os::unix::fs::symlink(&pw_cat, &pw_link).unwrap();
        let with_sym = std::env::join_paths([exec_dir, sym_dir]).unwrap();
        assert_eq!(find_player_in(&with_sym), Some(pw_link));

        let empty = std::env::join_paths([nonexec_dir, subdir_trap]).unwrap();
        assert_eq!(find_player_in(&empty), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn temp_wav_and_command_reject_relative_leading_dash_and_nul() {
        for bad in [
            "",
            ".",
            "relative",
            "rel/dir",
            "-v",
            "-foo/bar",
            "/tmp/a\0b",
        ] {
            let p = Path::new(bad);
            assert_eq!(
                write_temp_wav_in(p, b"RIFF").unwrap_err().kind(),
                std::io::ErrorKind::InvalidInput,
                "{bad:?}"
            );
            assert!(
                player_command(Path::new("/usr/bin/pw-play"), p).is_none(),
                "{bad:?}"
            );
        }
        let cmd = player_command(Path::new("/usr/bin/pw-play"), Path::new("/tmp/a.wav")).unwrap();
        assert_eq!(cmd.get_program(), "/usr/bin/pw-play");
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["/tmp/a.wav"]);
        assert!(crate::real_web_view_denied());
    }

    #[test]
    fn interrupt_recovers_from_poisoned_child_mutex() {
        let player = Arc::new(Player {
            child: Mutex::new(None),
        });
        let clone = player.clone();
        assert!(
            std::thread::spawn(move || {
                let _guard = clone.child.lock().unwrap();
                panic!("poison child mutex");
            })
            .join()
            .is_err()
        );
        assert!(player.child.is_poisoned());
        player.interrupt();
    }

    #[test]
    fn store_if_current_rejects_stale_and_recovers_poison() {
        let slot = Arc::new(Mutex::new(None::<u32>));
        let generation = AtomicU64::new(3);
        assert_eq!(store_if_current(&slot, 10, &generation, 2), Some(10));
        assert_eq!(*slot.lock().unwrap(), None);
        assert_eq!(store_if_current(&slot, 11, &generation, 3), None);
        assert_eq!(*slot.lock().unwrap(), Some(11));

        let poison = Arc::clone(&slot);
        assert!(
            std::thread::spawn(move || {
                let _g = poison.lock().unwrap();
                panic!("poison slot");
            })
            .join()
            .is_err()
        );
        generation.store(4, Ordering::SeqCst);
        assert_eq!(store_if_current(&slot, 12, &generation, 3), Some(12));
        assert_eq!(store_if_current(&slot, 13, &generation, 4), None);
        assert_eq!(*slot.lock().unwrap_or_else(|e| e.into_inner()), Some(13));
    }
}
