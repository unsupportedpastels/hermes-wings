//! Stub microphone input backend for platforms without capture support.

use super::AudioInError;

pub(super) struct Recorder;

pub(super) fn is_supported() -> bool {
    false
}

pub(super) fn start() -> Result<Recorder, AudioInError> {
    Err(AudioInError::Unsupported)
}

impl Recorder {
    pub(super) fn stop(self) -> Result<Vec<i16>, AudioInError> {
        Err(AudioInError::Unsupported)
    }

    pub(super) fn cancel(self) {}
}
