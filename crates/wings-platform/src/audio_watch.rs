//! Which audio device the user has chosen on Windows, so a stream can follow the choice.

use std::time::Duration;

use windows::Win32::Media::Audio::{EDataFlow, IMMDeviceEnumerator, eConsole};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::Result;

/// How often a stream looks whether it still runs on the chosen device.
pub(crate) const CHECK: Duration = Duration::from_secs(1);

pub(crate) type EndpointId = Vec<u16>;

/// The id of the default device for `flow`. COM must be initialized on this thread.
pub(crate) fn default_endpoint(
    devices: &IMMDeviceEnumerator,
    flow: EDataFlow,
) -> Result<EndpointId> {
    // SAFETY: `GetId` returns a terminated string that is ours to free once copied.
    unsafe {
        let id = devices.GetDefaultAudioEndpoint(flow, eConsole)?.GetId()?;
        let copy = id.as_wide().to_vec();
        CoTaskMemFree(Some(id.0.cast()));
        Ok(copy)
    }
}
