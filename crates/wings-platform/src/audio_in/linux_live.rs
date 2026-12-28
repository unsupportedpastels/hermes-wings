//! Recorders for sound that is cleaned and answered while it is captured.

use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

use super::{CaptureTool, build_args, select_recorder_in};
use crate::audio_in::{AudioInError, VOICE_CHANNELS, VOICE_SAMPLE_RATE_HZ};

/// Options that make a tool hand over sound as it is captured, not half a second at a time.
const fn prompt_args(tool: CaptureTool) -> &'static [&'static str] {
    match tool {
        CaptureTool::PwRecord => &["--latency=20ms"],
        CaptureTool::Parec => &["--latency-msec=20"],
        CaptureTool::Arecord => &["--period-time=10000", "--buffer-time=200000"],
    }
}

fn resolve_with(
    path: &OsStr,
    supports_pw_raw: impl FnMut(&Path) -> bool,
) -> Result<Command, AudioInError> {
    let (tool, bin) = select_recorder_in(path, supports_pw_raw).ok_or(AudioInError::Unavailable)?;
    let mut command = Command::new(&bin);
    command.args(prompt_args(tool));
    command.args(build_args(tool, VOICE_SAMPLE_RATE_HZ, VOICE_CHANNELS));
    Ok(command)
}

/// The recorder to run now; `prompt` when its sound is answered while it is captured.
#[cfg(not(test))]
pub(super) fn resolve(path: &OsStr, prompt: bool) -> Result<Command, AudioInError> {
    if prompt {
        resolve_with(path, super::cached_pw_record_supports_raw)
    } else {
        super::resolve_command_with(path, super::cached_pw_record_supports_raw)
    }
}

/// Whether this PipeWire tool takes raw samples. Tests never run one.
pub(in crate::audio_in) fn pipewire_takes_raw(bin: &Path) -> bool {
    #[cfg(test)]
    return bin.as_os_str().is_empty();
    #[cfg(not(test))]
    super::cached_pw_record_supports_raw(bin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn every_recorder_is_asked_for_sound_without_delay() {
        let dir = std::env::temp_dir().join(format!("wings-live-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, want) in [
            ("arecord", "--period-time=10000"),
            ("parec", "--latency-msec=20"),
            ("pw-record", "--latency=20ms"),
        ] {
            let bin = dir.join(name);
            std::fs::write(&bin, "").unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            let command = resolve_with(dir.as_os_str(), |_| true).unwrap();
            assert_eq!(command.get_program(), bin.as_os_str());
            assert!(command.get_args().any(|a| a == want), "{command:?}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
