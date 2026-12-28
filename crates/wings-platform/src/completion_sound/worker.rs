//! Bounded cue cache and background synthesis/playback worker for [`super::Sounds`].

use super::{MAX_CACHE_ENTRIES, render};
use crate::audio_out::{AudioSink, Pcm};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// Maximum queued non-interrupting completion cues retained while the worker is busy.
pub(super) const MAX_PENDING_SOUNDS: usize = 32;

/// Bounded LRU cache of rendered `(variant, volume)` cues.
#[derive(Default)]
pub(super) struct PcmCache {
    entries: HashMap<(u8, u8), Pcm>,
    pub(super) order: VecDeque<(u8, u8)>,
}

impl PcmCache {
    pub(super) fn get(&mut self, key: (u8, u8)) -> Option<Pcm> {
        let pcm = self.entries.get(&key)?.clone();
        self.touch(key);
        Some(pcm)
    }

    pub(super) fn insert(&mut self, key: (u8, u8), pcm: Pcm) {
        if let Some(slot) = self.entries.get_mut(&key) {
            *slot = pcm;
            self.touch(key);
            return;
        }
        while self.entries.len() >= MAX_CACHE_ENTRIES {
            let Some(oldest) = self.order.pop_front() else {
                self.entries.clear();
                break;
            };
            self.entries.remove(&oldest);
        }
        self.entries.insert(key, pcm);
        self.order.push_back(key);
    }

    fn touch(&mut self, key: (u8, u8)) {
        if let Some(pos) = self.order.iter().position(|k| *k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key);
    }

    pub(super) fn get_or_render(&mut self, key: (u8, u8)) -> Option<Pcm> {
        if let Some(pcm) = self.get(key) {
            return Some(pcm);
        }
        let pcm = render(key.0, key.1)?;
        self.insert(key, pcm.clone());
        Some(pcm)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}

struct SoundRequest {
    id: u8,
    volume: u8,
    generation: u64,
    interrupt: bool,
}

#[derive(Default)]
struct QueueState {
    pending: VecDeque<SoundRequest>,
    closed: bool,
}

type SinkFactory = Box<dyn FnOnce() -> Option<Box<dyn AudioSink>> + Send>;

/// Single background thread owning the platform [`AudioSink`] and bounded cue cache so
/// FFT reverb synthesis and playback never block the UI thread or move `!Send` sinks.
pub(super) struct SoundWorker {
    queue: Arc<(Mutex<QueueState>, Condvar)>,
    generation: Arc<AtomicU64>,
    factory: Option<SinkFactory>,
    started: bool,
}

impl SoundWorker {
    pub(super) fn new(
        factory: impl FnOnce() -> Option<Box<dyn AudioSink>> + Send + 'static,
    ) -> Self {
        Self {
            queue: Arc::new((Mutex::new(QueueState::default()), Condvar::new())),
            generation: Arc::new(AtomicU64::new(0)),
            factory: Some(Box::new(factory)),
            started: false,
        }
    }

    fn ensure_started(&mut self) -> bool {
        if !self.started
            && let Some(factory) = self.factory.take()
        {
            let queue = Arc::clone(&self.queue);
            let generation = Arc::clone(&self.generation);
            if std::thread::Builder::new()
                .name("wings-sound".into())
                .spawn(move || run_sound_worker(queue, generation, factory))
                .is_ok()
            {
                self.started = true;
            }
        }
        self.started
    }

    pub(super) fn enqueue(&mut self, id: u8, volume: u8, interrupt: bool) -> bool {
        #[cfg(not(test))]
        if super::real_audio_denied() {
            return false;
        }
        if !self.ensure_started() {
            return false;
        }
        let mut state = self.queue.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return false;
        }
        let generation = if interrupt {
            state.pending.clear();
            self.generation
                .fetch_add(1, Ordering::SeqCst)
                .wrapping_add(1)
        } else {
            if state.pending.len() >= MAX_PENDING_SOUNDS {
                state.pending.pop_front();
            }
            self.generation.load(Ordering::SeqCst)
        };
        state.pending.push_back(SoundRequest {
            id,
            volume,
            generation,
            interrupt,
        });
        self.queue.1.notify_one();
        true
    }
}

impl Drop for SoundWorker {
    fn drop(&mut self) {
        let mut state = self.queue.0.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        state.pending.clear();
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.queue.1.notify_one();
    }
}

struct CloseOnExit<'a>(&'a (Mutex<QueueState>, Condvar));

impl Drop for CloseOnExit<'_> {
    fn drop(&mut self) {
        let mut state = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        state.pending.clear();
        self.0.1.notify_one();
    }
}

fn run_sound_worker(
    queue: Arc<(Mutex<QueueState>, Condvar)>,
    generation: Arc<AtomicU64>,
    factory: SinkFactory,
) {
    let _close = CloseOnExit(&queue);
    let Some(mut sink) = factory() else {
        return;
    };
    let mut cache = PcmCache::default();
    loop {
        let req = {
            let guard = queue.0.lock().unwrap_or_else(|e| e.into_inner());
            let mut state = queue
                .1
                .wait_while(guard, |s| s.pending.is_empty() && !s.closed)
                .unwrap_or_else(|e| e.into_inner());
            let Some(req) = state.pending.pop_front() else {
                return;
            };
            req
        };
        if req.generation != generation.load(Ordering::SeqCst) {
            continue;
        }
        if req.interrupt {
            sink.stop();
        }
        let Some(pcm) = cache.get_or_render((req.id, req.volume)) else {
            continue;
        };
        if req.generation != generation.load(Ordering::SeqCst) {
            continue;
        }
        let _ = sink.play(pcm);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    struct DropNotifySink {
        plays: Arc<AtomicU64>,
        dropped: mpsc::Sender<()>,
    }

    impl AudioSink for DropNotifySink {
        fn play(&mut self, _pcm: Pcm) -> bool {
            self.plays.fetch_add(1, Ordering::SeqCst);
            true
        }
        fn stop(&mut self) {}
    }

    impl Drop for DropNotifySink {
        fn drop(&mut self) {
            let _ = self.dropped.send(());
        }
    }

    #[test]
    fn drop_clears_pending_before_worker_drains() {
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let plays = Arc::new(AtomicU64::new(0));
        let plays_sink = Arc::clone(&plays);
        let mut worker = SoundWorker::new(move || {
            let _ = gate_rx.recv();
            Some(Box::new(DropNotifySink {
                plays: plays_sink,
                dropped: done_tx,
            }))
        });
        let queue = Arc::clone(&worker.queue);
        assert!(worker.enqueue(8, 40, false));
        assert!(worker.enqueue(9, 40, false));
        assert_eq!(queue.0.lock().unwrap().pending.len(), 2);
        drop(worker);
        let state = queue.0.lock().unwrap();
        assert!(state.closed && state.pending.is_empty());
        drop(state);
        gate_tx.send(()).unwrap();
        done_rx.recv_timeout(Duration::from_secs(15)).unwrap();
        assert_eq!(plays.load(Ordering::SeqCst), 0);
    }
}
