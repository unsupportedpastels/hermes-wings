use super::presets::{A2, A3, A4, A5, B5, C3, C4, C5, C6, E4, E5, E6, G4, G5};
use super::*;
use crate::audio_out::{RecordingSink, SinkEvent};
use std::sync::{Arc, Mutex, mpsc};

const RATE: u32 = SAMPLE_RATE;

/// Last source stop per preset, hand-computed from Hermes Desktop's specs
/// (start + dur/decay + 0.02, noise bursts capped by their buffers).
const VOICE_SECONDS: [(u8, f64); 14] = [
    (1, 0.62),
    (2, 0.57),
    (3, 0.81),
    (4, 0.44),
    (5, 0.49),
    (6, 1.69),
    (7, 0.39),
    (8, 0.26),
    (9, 0.24),
    (10, 1.13),
    (11, 2.11),
    (12, 1.16),
    (13, 0.99),
    (14, 0.49),
];

fn peak(xs: impl Iterator<Item = f64>) -> f64 {
    xs.fold(0., |m, x| m.max(x.abs()))
}

/// Goertzel power of `freq` in `xs`.
fn power(xs: &[f64], freq: f64) -> f64 {
    let w = 2. * PI * freq / RATE as f64;
    let c = 2. * w.cos();
    let (mut s1, mut s2) = (0., 0.);
    for x in xs {
        let s = x + c * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    s1 * s1 + s2 * s2 - c * s1 * s2
}

#[test]
fn every_preset_lasts_as_desktop_schedules_it() {
    for (id, secs) in VOICE_SECONDS {
        assert!(
            (voices_seconds(id) - secs).abs() < 1e-9,
            "variant {id}: {}",
            voices_seconds(id)
        );
        let voices = render_voices(id, 100, RATE);
        let expect = (LEAD + secs) * RATE as f64;
        assert!(
            (voices.len() as f64 - expect).abs() < 1.5,
            "variant {id} voice length {}",
            voices.len()
        );
        let pcm = render(id, 100).expect("audible preset");
        // The room tail adds the 1.6 s impulse (full convolution: n + m − 1 samples).
        let total = voices.len() + (RATE as f64 * REVERB_SECONDS) as usize - 1;
        assert_eq!(pcm.samples.len(), total, "variant {id} total length");
        assert_eq!(pcm.sample_rate, RATE);
        assert!(
            pcm.samples.iter().any(|s| *s != 0),
            "variant {id} is silent"
        );
    }
    assert_eq!(render(NO_SOUND, 100), None, "None renders nothing");
    assert_eq!(render(1, 0), None, "0 % renders nothing");
}

/// Peak level follows `completionSoundMasterGain`: 0.96 × the loudest voice gain at 100 %,
/// half that at 50 %.
#[test]
fn peak_level_scales_with_volume() {
    // Tri-tone: three sines that barely overlap; the loudest is C6 at 0.045.
    let full = peak(render_voices(4, 100, RATE).into_iter());
    assert!((full - 0.045 * 0.96).abs() < 0.001, "tri-tone peak {full}");
    let half = peak(render_voices(4, 50, RATE).into_iter());
    assert!((full / half - 2.).abs() < 1e-9, "{full} / {half}");
    // IBM terminal: square at 0.038, normalised to a peak of about 1.
    let square = peak(render_voices(8, 100, RATE).into_iter());
    assert!(
        (square - 0.038 * 0.96).abs() < 0.038 * 0.96 * 0.08,
        "square peak {square}"
    );
    for id in 1..=VARIANT_COUNT {
        let a = peak(render(id, 100).unwrap().samples.iter().map(|s| *s as f64));
        let b = peak(render(id, 50).unwrap().samples.iter().map(|s| *s as f64));
        assert!((a / b - 2.).abs() < 0.02, "variant {id}: {a} vs {b}");
        assert!(a < i16::MAX as f64 * 0.5, "variant {id} must not clip: {a}");
    }
}

/// The loudest partial sits on the preset's main note (within ±3 %).
#[test]
fn dominant_frequency_matches_each_preset() {
    let notes = [A2, A3, A4, A5, B5, C3, C4, E4, E5, E6, G4, G5, C5, C6];
    for (id, expect) in [
        (1, C4),
        (2, C6),
        (3, C5),
        (6, A3),
        (7, G5),
        (8, B5),
        (10, G5),
        (11, A3),
        (13, A2),
    ] {
        let x = render_voices(id, 100, RATE);
        let best = notes
            .iter()
            .copied()
            .max_by(|a, b| power(&x, *a).total_cmp(&power(&x, *b)))
            .unwrap();
        assert_eq!(best, expect, "variant {id} dominant note");
        let at = power(&x, expect);
        assert!(
            at > power(&x, expect * 1.03) && at > power(&x, expect * 0.97),
            "variant {id} peak not on {expect}"
        );
    }
    // Modem chirp sweeps upward: more energy near 2200 Hz late than early.
    let x = render_voices(9, 100, RATE);
    let early = &x[..(0.05 * RATE as f64) as usize];
    assert!(power(early, 400.) > power(early, 2000.));
}

fn sounds() -> (Sounds, Arc<Mutex<Vec<SinkEvent>>>) {
    let rec = RecordingSink::default();
    let ev = rec.events.clone();
    (Sounds::with_sink(Some(Box::new(rec))), ev)
}

fn plays(events: &Arc<Mutex<Vec<SinkEvent>>>) -> Vec<Pcm> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            SinkEvent::Play(p) => Some(p.clone()),
            SinkEvent::Stop => None,
        })
        .collect()
}

#[test]
fn turn_end_plays_the_chosen_variant_once_per_session() {
    let (mut s, ev) = sounds();
    let prefs = SoundPrefs {
        sound_variant: 7,
        sound_volume: 30,
        ..SoundPrefs::default()
    };
    s.apply(&prefs);
    let t = Instant::now();
    assert!(s.turn_complete("a", t));
    assert_eq!(plays(&ev), vec![render(7, 30).unwrap()]);
    assert!(
        !s.turn_complete("a", t + Duration::from_millis(500)),
        "same session within 1 s"
    );
    assert!(
        s.turn_complete("b", t + Duration::from_millis(500)),
        "another session"
    );
    assert!(
        s.turn_complete("a", t + Duration::from_millis(1000)),
        "claim window passed"
    );
    assert_eq!(plays(&ev).len(), 3);
}

#[test]
fn mute_none_and_zero_volume_suppress_the_turn_end_cue() {
    let (mut s, ev) = sounds();
    let t = Instant::now();
    s.apply(&SoundPrefs {
        mute_sounds: true,
        ..SoundPrefs::default()
    });
    assert!(!s.turn_complete("a", t));
    s.apply(&SoundPrefs {
        sound_variant: 0,
        ..SoundPrefs::default()
    });
    assert!(!s.turn_complete("b", t));
    s.apply(&SoundPrefs {
        sound_volume: 0,
        ..SoundPrefs::default()
    });
    assert!(!s.turn_complete("c", t));
    assert!(ev.lock().unwrap().is_empty());
}

#[test]
fn preview_plays_through_mute_and_cuts_the_last_preview() {
    let (mut s, ev) = sounds();
    s.apply(&SoundPrefs {
        mute_sounds: true,
        sound_variant: 3,
        ..SoundPrefs::default()
    });
    assert!(s.preview(None));
    assert!(s.preview(Some(12)));
    let recorded = ev.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            SinkEvent::Stop,
            SinkEvent::Play(render(3, DEFAULT_VOLUME).unwrap()),
            SinkEvent::Stop,
            SinkEvent::Play(render(12, DEFAULT_VOLUME).unwrap()),
        ]
    );
    assert!(!s.preview(Some(0)), "None previews nothing");
}

#[test]
fn cache_never_exceeds_max_entries_across_thirty_distinct_cues() {
    let (mut s, ev) = sounds();
    for i in 0..30u8 {
        let variant = (i % 5) + 1;
        let volume = (i + 1) * 3;
        s.apply(&SoundPrefs {
            sound_variant: variant,
            sound_volume: volume,
            ..SoundPrefs::default()
        });
        assert!(s.preview(None));
        assert!(
            s.cached_len() <= MAX_CACHE_ENTRIES,
            "cache grew to {} after {} distinct cues",
            s.cached_len(),
            i + 1
        );
    }
    assert_eq!(s.cached_len(), MAX_CACHE_ENTRIES);
    assert_eq!(s.rendered.order.len(), MAX_CACHE_ENTRIES);
    assert_eq!(plays(&ev).len(), 30);
}

#[test]
fn pcm_cache_evicts_least_recently_used_entry() {
    let mut cache = PcmCache::default();
    let sample = |v: i16| Pcm {
        sample_rate: 8_000,
        samples: vec![v],
    };
    for i in 1..=(MAX_CACHE_ENTRIES as u8) {
        cache.insert((1, i), sample(i as i16));
    }
    // Touch the oldest entry so (1, 2) becomes least-recently used.
    assert_eq!(cache.get((1, 1)), Some(sample(1)));
    // Re-inserting an existing key updates it without growing past the cap.
    cache.insert((1, 3), sample(30));
    assert_eq!(cache.len(), MAX_CACHE_ENTRIES);
    // Inserting a new entry evicts (1, 2), keeping (1, 1) and updated (1, 3).
    cache.insert((2, 99), sample(99));
    assert_eq!(cache.len(), MAX_CACHE_ENTRIES);
    assert_eq!(cache.order.len(), MAX_CACHE_ENTRIES);
    assert_eq!(cache.get((1, 2)), None);
    assert_eq!(cache.get((1, 1)), Some(sample(1)));
    assert_eq!(cache.get((1, 3)), Some(sample(30)));
    assert_eq!(cache.get((2, 99)), Some(sample(99)));
}

#[test]
fn worker_renders_off_caller_thread_and_drops_stale_previews() {
    let rec = RecordingSink::default();
    let ev = rec.events.clone();
    let caller_id = std::thread::current().id();
    let worker_id = Arc::new(Mutex::new(None));
    let worker_id_slot = Arc::clone(&worker_id);
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let mut s = Sounds::with_worker(move || {
        let _ = gate_rx.recv();
        *worker_id_slot.lock().unwrap() = Some(std::thread::current().id());
        Some(Box::new(rec))
    });
    assert!(!s.preview(Some(NO_SOUND)));
    s.apply(&SoundPrefs {
        mute_sounds: true,
        sound_variant: 8,
        sound_volume: 40,
    });
    // Both previews are queued before the worker releases its gate; only 9 should render/play.
    assert!(s.preview(None));
    assert!(s.preview(Some(9)));
    gate_tx.send(()).unwrap();

    let expected = render(9, 40).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if worker_id.lock().unwrap().is_some() && !plays(&ev).is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "sound worker timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(s);
    assert_ne!(*worker_id.lock().unwrap(), Some(caller_id));
    assert_eq!(
        *ev.lock().unwrap(),
        vec![SinkEvent::Stop, SinkEvent::Play(expected)]
    );
}

#[test]
fn only_a_message_complete_naming_a_session_finishes_a_turn() {
    use serde_json::json;
    assert_eq!(
        finished_session(&json!({"type": "message.complete", "session_id": "s"})),
        Some("s")
    );
    assert_eq!(
        finished_session(&json!({"type": "message.complete", "session_id": ""})),
        None
    );
    assert_eq!(finished_session(&json!({"type": "message.complete"})), None);
    assert_eq!(
        finished_session(&json!({"type": "message.interim", "session_id": "s"})),
        None
    );
}

#[test]
fn variant_and_volume_resolve_like_desktop() {
    assert_eq!(resolve_variant(15), DEFAULT_VARIANT);
    assert_eq!(resolve_variant(-1), DEFAULT_VARIANT);
    assert_eq!(resolve_variant(0), 0);
    assert_eq!(resolve_volume(140), 100);
    assert!((master_gain(50) - 0.48).abs() < 1e-12);
    assert!((master_gain(100) - 0.96).abs() < 1e-12);
    assert_eq!(SoundPrefs::default().sound_volume, DEFAULT_VOLUME);
    assert_eq!(SoundPrefs::default().sound_variant, DEFAULT_VARIANT);
    assert_eq!(resolve_volume(-5), 0);
    assert_eq!(resolve_volume(i64::MAX), 100);
    assert_eq!(resolve_volume(i64::MIN), 0);
    assert!((master_gain(u8::MAX) - 0.96).abs() < 1e-12);
}

#[test]
fn render_voices_bounds_extreme_sample_rates_and_stays_finite() {
    assert!(render_voices(1, 100, 0).is_empty());
    // Sub-Nyquist rates for bandpass noise presets must stay finite rather than blowing up.
    for rate in [1, 3, 10, 500, 5_000] {
        for id in [2, 5, 8, 9, 13] {
            let samples = render_voices(id, u8::MAX, rate);
            assert!(
                samples.iter().all(|s| s.is_finite()),
                "non-finite sample for variant {id} at rate {rate}"
            );
        }
    }
    // Extreme rates clamp to MAX_SAMPLE_RATE instead of attempting a multi-GiB allocation.
    let capped = render_voices(8, 50, u32::MAX);
    let at_max = render_voices(8, 50, MAX_SAMPLE_RATE);
    assert_eq!(capped.len(), at_max.len());
    assert_eq!(capped, at_max);
}

#[test]
fn worker_queue_is_bounded_and_claims_cap_prevents_flood() {
    let (mut s, _ev) = sounds();
    let t = Instant::now();
    for i in 0..MAX_CLAIMS {
        assert!(s.turn_complete(&format!("s-{i}"), t));
    }
    assert!(!s.turn_complete("overflow", t));
    assert_eq!(s.claims.len(), MAX_CLAIMS);
    // Once the claim window expires, entries clear and new cues play again.
    assert!(s.turn_complete("after", t + CLAIM_INTERVAL));

    let rec = RecordingSink::default();
    let ev = rec.events.clone();
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let mut w = Sounds::with_worker(move || {
        let _ = gate_rx.recv();
        Some(Box::new(rec))
    });
    w.apply(&SoundPrefs {
        sound_variant: 8,
        sound_volume: 40,
        ..SoundPrefs::default()
    });
    for i in 0..(worker::MAX_PENDING_SOUNDS * 4) {
        assert!(w.turn_complete(&format!("flood-{i}"), t));
    }
    gate_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if plays(&ev).len() == worker::MAX_PENDING_SOUNDS {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "worker played {} of {} cues",
            plays(&ev).len(),
            worker::MAX_PENDING_SOUNDS
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(w);
}

#[test]
fn worker_stops_accepting_requests_when_sink_factory_returns_none() {
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let mut w = Sounds::with_worker(move || {
        let _ = done_tx.send(());
        None
    });
    assert!(w.preview(Some(1)));
    done_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while w.preview(Some(1)) {
        assert!(
            Instant::now() < deadline,
            "worker never closed after None sink"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}
