//! Audio output: one app-wide sink that plays mono signed 16-bit PCM.
//!
//! Hermes Desktop plays its cues through WebAudio (`lib/audio-context.ts`); Wings renders the same
//! cue to PCM (see `completion_sound`) and hands the buffer here. The sink queues buffers and
//! plays them in order, and `stop()` cuts the current one and drops the queue, so the speech lane
//! can stream int16 chunks through the same door.
//!
//! The platform effect sits behind [`AudioSink`]. Tests always get `RecordingSink`; the real
//! backends panic under `cfg(test)` so no test can play real audio.
//! They share one paced output (`audio_out/speaker.rs`), which also records what was played for
//! the echo canceller, and differ in the device behind it:
//! - macOS: an AudioToolbox `AudioQueue` (`audio_out/macos.rs`).
//! - Windows: shared-mode WASAPI (`audio_out/windows.rs`).
//! - Linux: `pw-play`, `paplay` or `aplay` reading raw samples (`audio_out/pipe.rs`). When only an
//!   old `pw-play` is there, each buffer is a temp WAV of its own (`audio_out/linux.rs`), and the
//!   echo canceller has no reference. With none of them on PATH, output is unavailable and the
//!   sound controls hide.
#[cfg(test)]
use std::sync::{Arc, Mutex};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
mod pipe;
mod speaker;
#[cfg(windows)]
mod windows;

/// One buffer of mono signed 16-bit PCM.
#[derive(Clone, Debug, PartialEq)]
pub struct Pcm {
    pub sample_rate: u32,
    pub samples: Vec<i16>,
}

/// Maximum sample count whose RIFF/WAVE encoding fits within `u32` chunk and byte lengths
/// (`44 + samples * 2 <= u32::MAX`).
const MAX_WAV_SAMPLES: usize = (u32::MAX - 44) as usize / 2;

/// Clamp sample count and sample rate so RIFF/WAVE header fields cannot overflow `u32`
/// or disagree with the emitted payload length (`byte_rate == sample_rate * 2`).
fn wav_layout(sample_rate: u32, sample_count: usize) -> (usize, u32, u32, u32) {
    let count = sample_count.min(MAX_WAV_SAMPLES);
    let data_len = (count * 2) as u32;
    let rate = sample_rate.min(u32::MAX / 2);
    let byte_rate = rate * 2;
    (count, data_len, rate, byte_rate)
}

impl Pcm {
    /// The buffer as a RIFF/WAVE file (PCM, 1 channel, 16 bit).
    ///
    /// Sample counts and sample rates exceeding the 32-bit RIFF/WAVE range are clamped so
    /// header lengths and byte rate never overflow or disagree with the payload.
    pub fn to_wav(&self) -> Vec<u8> {
        let (sample_count, data_len, sample_rate, byte_rate) =
            wav_layout(self.sample_rate, self.samples.len());
        let mut out = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&1u16.to_le_bytes()); // mono
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for s in &self.samples[..sample_count] {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }
}

/// The platform audio output.
pub trait AudioSink {
    /// Queue a buffer behind whatever is playing. Returns whether the sink took it.
    fn play(&mut self, pcm: Pcm) -> bool;
    /// Stop the current buffer and drop everything queued.
    fn stop(&mut self);
    /// Whether buffers follow each other without a gap.
    fn gapless(&self) -> bool {
        true
    }
}

/// What the recording sink saw.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SinkEvent {
    Play(Pcm),
    Stop,
}

/// Inert sink for tests: records every call, plays nothing.
#[cfg(test)]
#[derive(Default, Clone)]
pub(crate) struct RecordingSink {
    pub(crate) events: Arc<Mutex<Vec<SinkEvent>>>,
}

#[cfg(test)]
impl AudioSink for RecordingSink {
    fn play(&mut self, pcm: Pcm) -> bool {
        self.events.lock().unwrap().push(SinkEvent::Play(pcm));
        true
    }
    fn stop(&mut self) {
        self.events.lock().unwrap().push(SinkEvent::Stop);
    }
}

/// Whether this platform can play audio. Linux needs one of the players on PATH; without it
/// the sound controls are hidden rather than left without an effect.
pub fn available() -> bool {
    #[cfg(test)]
    {
        true
    }
    #[cfg(not(test))]
    {
        #[cfg(target_os = "linux")]
        let installed = linux::available;
        #[cfg(not(target_os = "linux"))]
        let installed = || cfg!(any(target_os = "macos", windows));
        !crate::completion_sound::real_audio_denied() && installed()
    }
}

/// The real sink for this platform, or None where output is unavailable or denied.
pub fn platform_sink() -> Option<Box<dyn AudioSink>> {
    #[cfg(not(test))]
    if crate::completion_sound::real_audio_denied() {
        return None;
    }
    if !available() {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        if linux::raw_player().is_some() {
            Some(Box::new(speaker::Speaker::new::<pipe::Pipe>()))
        } else {
            Some(Box::new(linux::PlayerSink::new()))
        }
    }
    #[cfg(target_os = "macos")]
    {
        Some(Box::new(speaker::Speaker::new::<macos::Queue>()))
    }
    #[cfg(windows)]
    {
        Some(Box::new(speaker::Speaker::new::<windows::Wasapi>()))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

/// A background thread that plays queued buffers one at a time through a blocking `play` and
/// can be interrupted. Only the Linux WAV fallback needs it.
#[cfg(target_os = "linux")]
pub(crate) mod worker {
    use super::Pcm;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::{Sender, channel};

    pub(crate) trait Blocking: Send + 'static {
        /// Play one buffer to the end, or until `interrupt` runs.
        fn play_blocking(&self, pcm: &Pcm, generation: &AtomicU64, gen_at_queue: u64);
        /// Cut the buffer `play_blocking` is playing now (called from another thread).
        fn interrupt(&self);
    }

    pub(crate) struct Worker<B: Blocking> {
        tx: Option<Sender<(u64, Pcm)>>,
        generation: Arc<AtomicU64>,
        #[cfg(not(test))]
        backend: Arc<B>,
        #[cfg(test)]
        _backend: Arc<B>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl<B: Blocking + Sync> Worker<B> {
        pub(crate) fn new(backend: B) -> Self {
            let (tx, rx) = channel::<(u64, Pcm)>();
            let generation = Arc::new(AtomicU64::new(0));
            let backend = Arc::new(backend);
            let (g, b) = (generation.clone(), backend.clone());
            let thread = std::thread::Builder::new()
                .name("wings-audio-out".into())
                .spawn(move || {
                    for (gen_at_queue, pcm) in rx {
                        // A stop after this buffer was queued drops it.
                        if gen_at_queue == g.load(Ordering::SeqCst) {
                            b.play_blocking(&pcm, &g, gen_at_queue);
                        }
                    }
                })
                .ok();
            Self {
                tx: Some(tx),
                generation,
                #[cfg(not(test))]
                backend,
                #[cfg(test)]
                _backend: backend,
                thread,
            }
        }

        #[cfg(not(test))]
        pub(crate) fn queue(&self, pcm: Pcm) -> bool {
            if crate::completion_sound::real_audio_denied() {
                return false;
            }
            self.tx.as_ref().is_some_and(|tx| {
                tx.send((self.generation.load(Ordering::SeqCst), pcm))
                    .is_ok()
            })
        }

        #[cfg(test)]
        pub(super) fn generation(&self) -> u64 {
            self.generation.load(Ordering::SeqCst)
        }

        #[cfg(test)]
        pub(super) fn generation_handle(&self) -> Arc<AtomicU64> {
            Arc::clone(&self.generation)
        }

        #[cfg(test)]
        pub(super) fn enqueue_for_test(&self, gen_at_queue: u64, pcm: Pcm) -> bool {
            self.tx
                .as_ref()
                .is_some_and(|tx| tx.send((gen_at_queue, pcm)).is_ok())
        }
    }

    impl<B: Blocking> Worker<B> {
        pub(crate) fn stop(&self) {
            self.generation.fetch_add(1, Ordering::SeqCst);
            #[cfg(not(test))]
            self.backend.interrupt();
        }
    }

    impl<B: Blocking> Drop for Worker<B> {
        fn drop(&mut self) {
            self.stop();
            self.tx.take();
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

/// Writes an executable stand-in for an audio tool. A process of its own writes it: a file this
/// one has open for writing cannot be run if another test starts a process at that moment.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn write_script(file: &std::path::Path, body: &str) {
    let done = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            "printf '#!/bin/sh\\n%s\\n' \"$2\" > \"$1\" && chmod 755 \"$1\"",
            "sh",
        ])
        .arg(file)
        .arg(body)
        .status();
    assert!(done.is_ok_and(|s| s.success()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_describes_mono_16_bit_pcm() {
        let pcm = Pcm {
            sample_rate: 48_000,
            samples: vec![0, 1, -1, i16::MAX],
        };
        let wav = pcm.to_wav();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1, "mono");
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            48_000
        );
        assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16, "16 bit");
        assert_eq!(u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]), 8);
        assert_eq!(wav.len(), 44 + 8);
        assert_eq!(&wav[50..52], &i16::MAX.to_le_bytes());
    }

    #[test]
    fn recording_sink_queues_and_stops_without_real_output() {
        let mut sink = RecordingSink::default();
        let a = Pcm {
            sample_rate: 24_000,
            samples: vec![1; 10],
        };
        assert!(sink.play(a.clone()));
        sink.stop();
        assert_eq!(
            *sink.events.lock().unwrap(),
            vec![SinkEvent::Play(a), SinkEvent::Stop]
        );
    }

    #[test]
    fn wav_layout_clamps_oversize_counts_and_rates_without_overflow() {
        assert_eq!(wav_layout(48_000, 4), (4, 8, 48_000, 96_000));
        assert_eq!(wav_layout(0, 0), (0, 0, 0, 0));
        let max_rate = u32::MAX / 2;
        assert_eq!(
            wav_layout(u32::MAX, 0),
            (0, 0, max_rate, max_rate * 2),
            "sample rate clamps so byte_rate stays sample_rate * 2"
        );
        for count in [
            MAX_WAV_SAMPLES,
            MAX_WAV_SAMPLES + 1,
            (u32::MAX / 2) as usize,
            usize::MAX,
        ] {
            let (clamped, data_len, rate, byte_rate) = wav_layout(max_rate + 1, count);
            assert_eq!(clamped, MAX_WAV_SAMPLES);
            assert_eq!(data_len, (clamped * 2) as u32);
            assert!(36u32.checked_add(data_len).is_some());
            assert!(44usize.checked_add(data_len as usize).is_some());
            assert_eq!(rate, max_rate);
            assert_eq!(byte_rate, rate * 2);
        }

        let wav = Pcm {
            sample_rate: u32::MAX,
            samples: vec![1, -1],
        }
        .to_wav();
        assert_eq!(wav.len(), 48);
        assert_eq!(u32::from_le_bytes([wav[4], wav[5], wav[6], wav[7]]), 40);
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            max_rate
        );
        assert_eq!(
            u32::from_le_bytes([wav[28], wav[29], wav[30], wav[31]]),
            max_rate * 2
        );
        assert_eq!(u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]), 4);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn worker_stop_bumps_generation_without_interrupting_backend_in_test() {
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
        use worker::{Blocking, Worker};

        struct CountingBackend(Arc<AtomicUsize>);
        impl Blocking for CountingBackend {
            fn play_blocking(&self, _pcm: &Pcm, _generation: &AtomicU64, _gen_at_queue: u64) {}
            fn interrupt(&self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let interrupts = Arc::new(AtomicUsize::new(0));
        let worker = Worker::new(CountingBackend(interrupts.clone()));
        let generation = worker.generation_handle();
        assert_eq!(worker.generation(), 0);
        worker.stop();
        assert_eq!(worker.generation(), 1);
        assert_eq!(interrupts.load(Ordering::SeqCst), 0);
        drop(worker);
        assert_eq!(generation.load(Ordering::SeqCst), 2);
        assert_eq!(interrupts.load(Ordering::SeqCst), 0);

        let direct = Arc::new(AtomicUsize::new(0));
        CountingBackend(direct.clone()).interrupt();
        assert_eq!(direct.load(Ordering::SeqCst), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn worker_passes_generation_and_skips_stale_queue_entries() {
        use std::sync::atomic::{AtomicU64, Ordering};
        use worker::{Blocking, Worker};

        struct RecordingBackend {
            seen: Arc<Mutex<Vec<(u64, u64)>>>,
            done: Arc<std::sync::Condvar>,
        }
        impl Blocking for RecordingBackend {
            fn play_blocking(&self, _pcm: &Pcm, generation: &AtomicU64, gen_at_queue: u64) {
                self.seen
                    .lock()
                    .unwrap()
                    .push((generation.load(Ordering::SeqCst), gen_at_queue));
                self.done.notify_all();
            }
            fn interrupt(&self) {}
        }

        let seen = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(std::sync::Condvar::new());
        let worker = Worker::new(RecordingBackend {
            seen: Arc::clone(&seen),
            done: Arc::clone(&done),
        });
        let pcm = || Pcm {
            sample_rate: 8_000,
            samples: vec![1],
        };
        assert!(worker.enqueue_for_test(99, pcm()));
        assert!(worker.enqueue_for_test(0, pcm()));
        let guard = seen.lock().unwrap();
        let (guard, wait) = done
            .wait_timeout_while(guard, std::time::Duration::from_secs(2), |v| v.is_empty())
            .unwrap();
        assert!(!wait.timed_out());
        assert_eq!(*guard, vec![(0, 0)]);
        drop(guard);
        drop(worker);
    }
}
