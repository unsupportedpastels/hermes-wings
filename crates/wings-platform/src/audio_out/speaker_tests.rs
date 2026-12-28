use super::*;
use crate::audio_out::AudioSink;
use std::sync::Mutex;
use std::time::Instant;

/// Devices opened, and what they do.
#[derive(Default)]
struct Bench {
    opened: u64,
    closed: u64,
    /// Devices opened from now on do not exist.
    none: bool,
    /// The device in use stops asking for samples.
    hang: bool,
}

/// Declares a device of its own for one test, since a [`Speaker`] opens devices by type.
macro_rules! bench {
    ($bench:ident, $device:ident) => {
        static $bench: Mutex<Bench> = Mutex::new(Bench {
            opened: 0,
            closed: 0,
            none: false,
            hang: false,
        });
        struct $device {
            stop: Arc<AtomicBool>,
            pump: Option<JoinHandle<()>>,
        }
        impl Device for $device {
            fn open(feed: Arc<Feed>) -> Option<Self> {
                let mut bench = $bench.lock().unwrap();
                if bench.none {
                    return None;
                }
                (bench.opened, bench.hang) = (bench.opened + 1, false);
                let stop = Arc::new(AtomicBool::new(false));
                let flag = Arc::clone(&stop);
                // Ten times faster than sound, to keep the tests short.
                let pump = std::thread::spawn(move || {
                    let mut out = [0; PIECE];
                    while !flag.load(Ordering::Acquire) {
                        if !$bench.lock().unwrap().hang {
                            feed.pull(&mut out);
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    }
                });
                Some(Self {
                    stop,
                    pump: Some(pump),
                })
            }
        }
        impl Drop for $device {
            fn drop(&mut self) {
                self.stop.store(true, Ordering::Release);
                self.pump.take().unwrap().join().unwrap();
                $bench.lock().unwrap().closed += 1;
            }
        }
    };
}

fn pcm(value: i16, samples: usize) -> Pcm {
    Pcm {
        sample_rate: OUT_RATE,
        samples: vec![value; samples],
    }
}

/// Every sample played so far that is not silence.
fn played(track: &Track) -> Vec<i16> {
    let (written, _) = track.head();
    assert!(
        (written as usize) < track.len(),
        "the test outran its record"
    );
    (0..written as i64)
        .map(|i| track.get(i, written))
        .filter(|&s| s != 0)
        .collect()
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(10), "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn record() -> Arc<Track> {
    Arc::new(Track::new(OUT_RATE as usize * 60))
}

#[test]
fn the_record_holds_exactly_what_was_played() {
    bench!(BENCH, Plain);
    let track = record();
    let mut speaker = Speaker::with_track::<Plain>(Arc::clone(&track));
    assert!(speaker.play(pcm(5, 20_000)) && speaker.play(pcm(6, 7)));
    until("both sounds", || played(&track).len() == 20_007);
    let heard = played(&track);
    assert!(heard[..20_000].iter().all(|&s| s == 5) && heard[20_000..] == [6; 7]);
    // A device keeps asking between sounds and gets silence, which is on record too.
    let (written, _) = track.head();
    until("silence", || track.head().0 > written + 4_800);
    drop(speaker);
    let bench = BENCH.lock().unwrap();
    assert_eq!((bench.opened, bench.closed), (1, 1));
}

#[test]
fn stop_drops_what_waits_and_the_next_sound_plays() {
    bench!(BENCH, Stopped);
    let track = record();
    let mut speaker = Speaker::with_track::<Stopped>(Arc::clone(&track));
    assert!(speaker.play(pcm(5, 10 * OUT_RATE as usize)));
    until("a start", || !played(&track).is_empty());
    speaker.stop();
    let at_stop = played(&track).len();
    std::thread::sleep(Duration::from_millis(60));
    let after = played(&track).len();
    assert!(
        after - at_stop < 3 * WAITING,
        "{} samples more",
        after - at_stop
    );
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(played(&track).len(), after, "it went on");
    assert!(speaker.play(pcm(6, 500)));
    until("the next sound", || {
        played(&track).iter().filter(|&&s| s == 6).count() == 500
    });
    assert_eq!(played(&track).len(), after + 500);
}

#[test]
fn a_device_that_goes_away_is_replaced_and_a_missing_one_is_said() {
    bench!(BENCH, Unplugged);
    let track = record();
    let mut speaker = Speaker::with_track::<Unplugged>(Arc::clone(&track));
    let total = 60_000;
    assert!(speaker.play(pcm(5, total)));
    until("a start", || !played(&track).is_empty());
    BENCH.lock().unwrap().hang = true;
    until("the rest on the next device", || {
        played(&track).len() == total
    });
    assert_eq!(BENCH.lock().unwrap().opened, 2);

    // Nothing to switch to.
    assert!(speaker.play(pcm(5, total)));
    {
        let mut bench = BENCH.lock().unwrap();
        (bench.hang, bench.none) = (true, true);
    }
    until("the failure", || !speaker.play(pcm(5, 10)));
    drop(speaker);
    let mut speaker = Speaker::with_track::<Unplugged>(record());
    assert!(!speaker.play(pcm(5, 10)));
}

#[test]
fn a_sound_at_another_rate_is_converted_once() {
    bench!(BENCH, Converted);
    let track = record();
    let mut speaker = Speaker::with_track::<Converted>(Arc::clone(&track));
    let mut slow = pcm(4_000, 24_000);
    slow.sample_rate = 24_000;
    assert!(speaker.play(slow));
    until("a second of sound", || played(&track).len() >= 47_900);
    std::thread::sleep(Duration::from_millis(30));
    let heard = played(&track);
    assert!(heard.len() < 48_100, "{}", heard.len());
    let steady = &heard[1_000..47_000];
    assert!(steady.iter().all(|&s| (3_990..=4_010).contains(&s)));
}

#[test]
fn stop_also_drops_what_already_waits_for_the_device() {
    bench!(BENCH, Never);
    let mut worker = Worker::<Never> {
        feed: Arc::new(Feed::new(record())),
        turn: Arc::default(),
        failed: Arc::default(),
        device: None,
        resampler: Resampler::new(OUT_RATE, OUT_RATE),
    };
    let mut out = [0; 3];
    worker.feed.waiting.write([5; 100].into_iter(), 1);
    worker.feed.pull(&mut out);
    assert_eq!((out, worker.feed.left()), ([5; 3], 97));
    worker.cut();
    worker.feed.pull(&mut out);
    assert_eq!((out, worker.feed.left()), ([0; 3], 0));
    worker.feed.waiting.write([6; 2].into_iter(), 2);
    worker.feed.pull(&mut out);
    assert_eq!(out, [6, 6, 0]);
    assert_eq!(BENCH.lock().unwrap().opened, 0);
}
