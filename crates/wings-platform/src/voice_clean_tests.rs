use super::*;
use crate::voice_sim::*;

const SECOND: usize = RATE;

/// Runs a whole recording through a fresh cleaner.
fn run(mic: &[i16], played: &[i16]) -> Heard {
    let (mut cleaner, mut all) = (Cleaner::new(), Heard::default());
    let (mic, played) = (mic.as_chunks::<FRAME>().0, played.as_chunks::<FRAME>().0);
    for (mic, played) in mic.iter().zip(played) {
        let frame = cleaner.push(mic, played);
        if let Some(heard) = frame.unwrap() {
            all.samples.extend(heard.samples);
            all.clean.extend(heard.clean);
            all.speech.extend(heard.speech);
        }
    }
    all
}

/// The conversation ignores anything fainter, whatever it sounds like (`voice_barge.rs`).
const FAINT: f64 = 215.0;

/// Share of windows between two moments that count as speech.
fn speech_share(heard: &Heard, from: f32, to: f32) -> f32 {
    let at = |t: f32| (t * RATE as f32) as usize / WINDOW;
    let part = at(from)..at(to).min(heard.speech.len());
    let level = |w: usize| power(&heard.clean[w * WINDOW..][..WINDOW]).sqrt();
    let speech = |&w: &usize| heard.speech[w] >= voice_tuning::SPEECH_SCORE && level(w) >= FAINT;
    part.clone().filter(speech).count() as f32 / part.len() as f32
}

/// Echo reduction in dB over the part from `from` seconds on.
fn reduction(mic: &[i16], heard: &Heard, from: usize) -> f64 {
    let end = heard.clean.len();
    louder(
        power(&mic[from * SECOND..end]),
        power(&heard.clean[from * SECOND..end]),
    )
}

#[test]
fn the_voice_of_hermes_is_taken_out_of_the_microphone() {
    let played = looped(&voice(HERMES, 0.0), 14);
    println!("room, echo level, delay | reduction | windows taken for speech raw -> cleaned");
    for (name, room) in [("laptop", Room::LAPTOP), ("desk", Room::DESK)] {
        for gain in [-12.0, 0.0, 6.0] {
            for delay_ms in [30, 110, 250] {
                let room = Room {
                    gain,
                    delay_ms,
                    ..room
                };
                let mic = microphone(&[&room.echo(&played), &noise(played.len(), -65.0)]);
                let heard = run(&mic, &played);
                let less = reduction(&mic, &heard, 5);
                let silence = vec![0; played.len()];
                let before = speech_share(&run(&mic, &silence), 5.0, 14.0);
                let after = speech_share(&heard, 5.0, 14.0);
                println!(
                    "{name}, {gain:+} dB, {delay_ms} ms | {less:.1} dB | {before:.2} -> {after:.2}"
                );
                assert!(
                    less > 20.0,
                    "{name} {gain} dB {delay_ms} ms: only {less:.1} dB"
                );
                assert!(
                    after < 0.05,
                    "{name} {gain} dB {delay_ms} ms: {after} still speech"
                );
                assert!(before > 0.4, "the raw echo is speech: {before}");
            }
        }
    }
}

#[test]
fn the_user_is_heard_over_the_reply() {
    let (played, user) = (looped(&voice(HERMES, 0.0), 12), voice(USER, 0.0));
    let length = user.len() as f32 / RATE as f32;
    for (name, room) in [("laptop", Room::LAPTOP), ("desk", Room::DESK)] {
        let talk = starting_at(&user, 7.0);
        let fan = noise(played.len(), -60.0);
        let mic = microphone(&[&room.echo(&played), &talk, &fan]);
        let heard = run(&mic, &played);
        let (quiet, talking) = (
            speech_share(&heard, 4.0, 7.0),
            speech_share(&heard, 7.1, 7.0 + length),
        );
        println!("{name}: speech in {quiet:.2} of windows before, {talking:.2} while talking");
        assert!(quiet < 0.05 && talking > 0.5, "{name}: {quiet} {talking}");
    }
}

#[test]
fn headphones_and_silence_leave_the_voice_alone() {
    let user = voice(USER, 0.0);
    let talk = microphone(&[&starting_at(&user, 3.0), &noise(9 * SECOND, -70.0)]);
    let quiet = vec![0; talk.len()];
    let alone = run(&talk, &quiet);
    // Nothing plays: the recording is the microphone, sample for sample.
    assert_eq!(alone.samples, talk[..alone.samples.len()]);
    // Hermes talks into the user's ears only: there is no echo to remove.
    let headphones = run(&talk, &looped(&voice(HERMES, 0.0), 9));
    let during = 3 * SECOND..3 * SECOND + user.len();
    // With headphones the canceller mutes the odd syllable; interrupting still works, see the
    // conversation tests in `wings-app`.
    for (name, heard, least) in [
        ("nothing plays", &alone, 0.6),
        ("headphones", &headphones, 0.35),
    ] {
        let lost = louder(
            power(&talk[during.clone()]),
            power(&heard.clean[during.clone()]),
        );
        println!("{name}: the voice loses {lost:.1} dB");
        // The canceller holds back a little while something plays.
        assert!(lost.abs() < 5.0, "{name}: {lost:.1} dB");
        let share = speech_share(heard, 3.1, 3.0 + user.len() as f32 / RATE as f32);
        assert!(share > least, "{name}: {share}");
    }
}

#[test]
fn a_fan_is_not_speech_but_a_voice_over_it_is() {
    let user = voice(USER, 0.0);
    for level in [-60.0, -45.0, -38.0] {
        let fan = noise(10 * SECOND, level);
        let mic = microphone(&[&fan, &starting_at(&user, 6.0)]);
        let heard = run(&mic, &vec![0; mic.len()]);
        let before = speech_share(&heard, 1.0, 5.9);
        let during = speech_share(&heard, 6.1, 6.0 + user.len() as f32 / RATE as f32);
        println!("fan at {level} dBFS: speech {before:.2} without a voice, {during:.2} with");
        assert!(before < 0.03 && during > 0.5, "{level}: {before} {during}");
    }
}

#[test]
fn a_silent_reference_does_not_slow_the_canceller_down() {
    // Denormal numbers once made a silent reference 10 to 50 times slower (sonora issue 34).
    let played = looped(&voice(HERMES, 0.0), 4);
    let mic = microphone(&[&Room::DESK.echo(&played), &noise(4 * SECOND, -60.0)]);
    let (mut cleaner, silence) = (Cleaner::new(), [0; FRAME]);
    let mut pass = |reference: Option<&[i16]>| {
        let started = std::time::Instant::now();
        for (i, mic) in mic.as_chunks::<FRAME>().0.iter().enumerate() {
            let played = reference.map_or(&silence, |r| &r.as_chunks::<FRAME>().0[i]);
            let _ = cleaner.push(mic, played);
        }
        started.elapsed().as_secs_f64() * 1_000.0 / (mic.len() / SECOND) as f64
    };
    let busy = pass(Some(&played));
    let silent: Vec<f64> = (0..10).map(|_| pass(None)).collect();
    let worst = silent.iter().copied().fold(0.0, f64::max);
    println!(
        "CPU per second of sound: {busy:.2} ms while playing, at most {worst:.2} ms in silence"
    );
    assert!(worst < busy * 3.0, "{busy} ms, then {silent:?}");
}
