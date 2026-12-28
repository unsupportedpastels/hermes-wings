//! Windows audio output: shared-mode WASAPI, refilled from a thread of its own. Platform-only.
//!
//! Windows converts the samples to the device's own format. A stream stays with the device it was
//! opened on, so the thread also notices when the user picks another one.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::Result as WinResult;

use super::speaker::{Device, Feed};
use crate::audio_ref::OUT_RATE;
use crate::audio_watch::{CHECK, EndpointId, default_endpoint};

/// Room for 100 ms, in units of 100 ns.
const BUFFER: i64 = 1_000_000;
/// Samples kept in the device: 40 ms. Windows takes 10 ms at a time.
const AHEAD: u32 = OUT_RATE / 25;
const POLL: Duration = Duration::from_millis(5);

const FORMAT: WAVEFORMATEX = WAVEFORMATEX {
    wFormatTag: WAVE_FORMAT_PCM as u16,
    nChannels: 1,
    nSamplesPerSec: OUT_RATE,
    nAvgBytesPerSec: OUT_RATE * 2,
    nBlockAlign: 2,
    wBitsPerSample: 16,
    cbSize: 0,
};

pub(super) struct Wasapi {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Device for Wasapi {
    fn open(feed: Arc<Feed>) -> Option<Self> {
        if crate::completion_sound::real_audio_denied() {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (flag, (ready, opened)) = (Arc::clone(&stop), channel());
        let thread = std::thread::Builder::new()
            .name("wings-wasapi-out".into())
            .spawn(move || {
                // SAFETY: COM is balanced on this thread after `run` dropped its interfaces.
                unsafe {
                    if CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() {
                        let _ = run(&feed, &flag, &ready);
                        CoUninitialize();
                    }
                }
            })
            .ok()?;
        let device = Self {
            stop,
            thread: Some(thread),
        };
        opened.recv().is_ok().then_some(device)
    }

    fn alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
}

impl Drop for Wasapi {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn open() -> WinResult<(IMMDeviceEnumerator, EndpointId, IAudioClient)> {
    // SAFETY: COM is initialized on this thread; every pointer passed on is valid for its call.
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let id = default_endpoint(&devices, eRender)?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER, 0, &FORMAT, None)?;
        Ok((devices, id, client))
    }
}

/// Keeps the device fed until `stop`, or until it fails or is no longer the default.
fn run(feed: &Feed, stop: &AtomicBool, ready: &Sender<()>) -> WinResult<()> {
    let (devices, id, client) = open()?;
    // SAFETY: `client` was initialized by `open`.
    let render: IAudioRenderClient = unsafe { client.GetService()? };
    // SAFETY: as above.
    let room = unsafe { client.GetBufferSize()? };
    let target = AHEAD.min(room);
    let mut checked = Instant::now();
    fill(feed, &client, &render, target)?;
    // SAFETY: `client` is initialized and holds its first samples.
    unsafe { client.Start()? };
    let _ = ready.send(());
    while !stop.load(Ordering::Acquire) {
        std::thread::sleep(POLL);
        fill(feed, &client, &render, target)?;
        if checked.elapsed() >= CHECK {
            checked = Instant::now();
            if default_endpoint(&devices, eRender).is_ok_and(|now| now != id) {
                break;
            }
        }
    }
    // SAFETY: `client` is live.
    unsafe { client.Stop() }
}

fn fill(
    feed: &Feed,
    client: &IAudioClient,
    render: &IAudioRenderClient,
    target: u32,
) -> WinResult<()> {
    // SAFETY: both interfaces belong to one live stream.
    let want = target.saturating_sub(unsafe { client.GetCurrentPadding()? });
    if want == 0 {
        return Ok(());
    }
    // SAFETY: WASAPI hands out room for `want` frames of one 16-bit sample, aligned to a frame,
    // which stays ours until `ReleaseBuffer`.
    unsafe {
        let data = render.GetBuffer(want)?;
        feed.pull(std::slice::from_raw_parts_mut(data.cast(), want as usize));
        render.ReleaseBuffer(want, 0)
    }
}
