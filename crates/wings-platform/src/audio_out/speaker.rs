//! The output every platform shares: sounds are queued, converted to one sample rate and pulled by
//! the device in small pieces.
//!
//! The device gets its samples from [`Feed::pull`], which also writes them down for the echo
//! canceller. What is on that record is exactly what was played: silence, cuts and volume included.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

use super::Pcm;
use crate::audio_ref::{self, OUT_RATE};
use crate::audio_track::{Resampler, Track, now_ns};

/// Sound waiting for the device: enough to ride out a busy moment, little enough to stop quickly.
const WAITING: usize = OUT_RATE as usize / 5;
const PIECE: usize = OUT_RATE as usize / 100;
const POLL: Duration = Duration::from_millis(5);
/// An open device that takes nothing for this long is gone, as when headphones are unplugged.
const STUCK_NS: u64 = 700_000_000;
/// How long an idle device stays open. During a conversation it stays open throughout.
const LINGER_NS: u64 = 2_000_000_000;

/// Hands samples to an audio callback. Never waits, allocates or locks on that side.
#[derive(Debug)]
pub(crate) struct Feed {
    waiting: Track,
    taken: AtomicU64,
    /// Everything before this was stopped.
    cut: AtomicU64,
    played: Arc<Track>,
}

impl Feed {
    fn new(played: Arc<Track>) -> Self {
        Self {
            waiting: Track::new(WAITING),
            taken: AtomicU64::new(0),
            cut: AtomicU64::new(0),
            played,
        }
    }

    /// Fills `out` with what comes next, and with silence when there is nothing.
    pub(crate) fn pull(&self, out: &mut [i16]) {
        let (written, _) = self.waiting.head();
        let cut = self.cut.load(Ordering::Acquire);
        let from = self.taken.load(Ordering::Relaxed).max(cut);
        let count = (written.saturating_sub(from)).min(out.len() as u64);
        for (i, out) in out.iter_mut().enumerate() {
            // Past the end this reads silence.
            *out = self.waiting.get((from + i as u64) as i64, written);
        }
        self.taken.store(from + count, Ordering::Release);
        self.played.write(out.iter().copied(), now_ns());
    }

    fn left(&self) -> usize {
        let from = self.taken.load(Ordering::Acquire);
        let from = from.max(self.cut.load(Ordering::Acquire));
        self.waiting.head().0.saturating_sub(from) as usize
    }

    /// When the device last asked for samples.
    fn asked_at(&self) -> u64 {
        self.played.head().1
    }
}

/// An open output device. Dropping it closes it.
pub(super) trait Device: Sized {
    fn open(feed: Arc<Feed>) -> Option<Self>;
    /// False once the device has gone away or is no longer the one the user listens to.
    fn alive(&self) -> bool {
        true
    }
}

enum Order {
    Open(Sender<bool>),
    Play(u64, Pcm),
}

/// Plays queued sounds in order on a device of type `D`.
pub(super) struct Speaker {
    orders: Option<Sender<Order>>,
    /// Bumped by `stop`; sounds queued before it are dropped.
    turn: Arc<AtomicU64>,
    failed: Arc<AtomicBool>,
    opened: bool,
    thread: Option<JoinHandle<()>>,
}

impl Speaker {
    pub(super) fn new<D: Device + 'static>() -> Self {
        Self::with_track::<D>(audio_ref::new_output())
    }

    fn with_track<D: Device + 'static>(played: Arc<Track>) -> Self {
        let (tx, orders) = channel();
        let turn = Arc::new(AtomicU64::new(0));
        let failed = Arc::new(AtomicBool::new(false));
        let (stopped, broken) = (Arc::clone(&turn), Arc::clone(&failed));
        // The device lives and dies on this thread; it need not be movable.
        let work = move || {
            let worker = Worker::<D> {
                feed: Arc::new(Feed::new(played)),
                turn: stopped,
                failed: broken,
                device: None,
                resampler: Resampler::new(OUT_RATE, OUT_RATE),
            };
            worker.run(&orders);
        };
        let thread = std::thread::Builder::new()
            .name("wings-audio-out".into())
            .spawn(work)
            .ok();
        Self {
            orders: Some(tx),
            turn,
            failed,
            opened: false,
            thread,
        }
    }

    fn order(&self, order: Order) -> bool {
        self.orders
            .as_ref()
            .is_some_and(|tx| tx.send(order).is_ok())
    }
}

impl super::AudioSink for Speaker {
    fn play(&mut self, pcm: Pcm) -> bool {
        if pcm.sample_rate == 0 || self.failed.load(Ordering::Acquire) {
            return false;
        }
        if !self.opened {
            // The first sound says whether there is a device at all.
            let (tx, rx) = channel();
            self.opened = self.order(Order::Open(tx)) && rx.recv().unwrap_or(false);
        }
        self.opened && self.order(Order::Play(self.turn.load(Ordering::Acquire), pcm))
    }

    fn stop(&mut self) {
        self.turn.fetch_add(1, Ordering::AcqRel);
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.turn.fetch_add(1, Ordering::AcqRel);
        self.orders = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Worker<D> {
    feed: Arc<Feed>,
    turn: Arc<AtomicU64>,
    failed: Arc<AtomicBool>,
    device: Option<(D, u64)>,
    resampler: Resampler,
}

impl<D: Device> Worker<D> {
    fn run(mut self, orders: &Receiver<Order>) {
        let (mut turn, mut busy_at) = (0, now_ns());
        loop {
            // The end of the sound is only known once nothing follows it.
            let order = match orders.recv_timeout(POLL) {
                Ok(order) => order,
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    if self.turn.load(Ordering::Acquire) != turn {
                        turn = self.cut();
                    }
                    if self.feed.left() > 0 {
                        busy_at = now_ns();
                        self.revive();
                    } else if self.device.is_some()
                        && !audio_ref::wanted()
                        && now_ns() - busy_at > LINGER_NS
                    {
                        self.device = None;
                    }
                    if self.device.is_none() {
                        // Nothing runs while nothing plays.
                        match orders.recv() {
                            Ok(order) => order,
                            Err(_) => return,
                        }
                    } else {
                        continue;
                    }
                }
            };
            match order {
                Order::Open(reply) => {
                    let _ = reply.send(self.open());
                }
                Order::Play(at, pcm) => {
                    let now = self.turn.load(Ordering::Acquire);
                    if now != turn {
                        turn = self.cut();
                    }
                    if at == now {
                        self.play(&pcm, now);
                    }
                    busy_at = now_ns();
                }
            }
        }
    }

    fn cut(&mut self) -> u64 {
        let turn = self.turn.load(Ordering::Acquire);
        self.feed
            .cut
            .store(self.feed.waiting.head().0, Ordering::Release);
        self.resampler = Resampler::new(OUT_RATE, OUT_RATE);
        turn
    }

    fn open(&mut self) -> bool {
        if self.device.is_none() {
            self.device = D::open(Arc::clone(&self.feed)).map(|d| (d, now_ns()));
        }
        self.device.is_some()
    }

    /// Replaces a device that went away. What it had not taken yet is played on the next one.
    fn revive(&mut self) {
        if let Some((device, since)) = &self.device {
            let last = self.feed.asked_at().max(*since);
            if device.alive() && now_ns().saturating_sub(last) < STUCK_NS {
                return;
            }
            self.device = None;
        }
        if !self.open() {
            self.failed.store(true, Ordering::Release);
        }
    }

    fn play(&mut self, pcm: &Pcm, turn: u64) {
        if self.resampler.from() != pcm.sample_rate {
            let end = self.resampler.finish();
            self.wait_in(&end, turn);
            self.resampler = Resampler::new(pcm.sample_rate, OUT_RATE);
        }
        // Converted bit by bit, so stopping a long clip does not wait for all of it.
        for part in pcm.samples.chunks(8_192) {
            let samples = self.resampler.push(part);
            if !self.wait_in(&samples, turn) {
                return;
            }
        }
    }

    /// Queues samples as the device makes room. False when they were stopped.
    fn wait_in(&mut self, samples: &[i16], turn: u64) -> bool {
        for piece in samples.chunks(PIECE) {
            loop {
                if self.turn.load(Ordering::Acquire) != turn {
                    return false;
                }
                self.revive();
                if self.device.is_none() {
                    return false;
                }
                if self.feed.left() + piece.len() <= self.feed.waiting.len() {
                    break;
                }
                std::thread::sleep(POLL);
            }
            self.feed.waiting.write(piece.iter().copied(), now_ns());
        }
        true
    }
}

#[cfg(test)]
#[path = "speaker_tests.rs"]
mod tests;
