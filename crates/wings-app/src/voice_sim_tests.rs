//! The whole way from a simulated room to "the user is talking", before and after cleaning.

use super::*;
use wings_platform::voice_clean::{Cleaner, FRAME};

#[path = "../../wings-platform/src/voice_sim.rs"]
mod room;
use room::*;

/// When the reply was cut, in seconds from its start.
fn cut_at(mic: &[i16], played: &[i16], clean: bool) -> Option<f32> {
    let mut rig = Rig::speaking();
    let mut cleaner = Cleaner::new();
    let mut raw = Vec::new();
    let (mic, played) = (mic.as_chunks::<FRAME>().0, played.as_chunks::<FRAME>().0);
    let frames = mic.iter().zip(played);
    for (n, (mic, played)) in frames.enumerate() {
        let heard = if clean {
            let frame = cleaner.push(mic, played);
            frame.unwrap()
        } else {
            raw.extend(mic);
            (raw.len() == 1_280).then(|| Heard::raw(std::mem::take(&mut raw)))
        };
        let out = heard.map(|h| rig.0.frame(&h)).unwrap_or_default();
        if out.contains(&Effect::StopSpeech) {
            return Some((n + 1) as f32 / 100.0);
        }
    }
    None
}

#[derive(Default)]
struct Tally {
    false_cuts: usize,
    missed: usize,
    reaction: Vec<f32>,
}

impl Tally {
    /// Counts one run in which the user spoke from `from` seconds on.
    fn add(&mut self, cut: Option<f32>, from: f32, until: f32) {
        match cut {
            Some(at) if at < from => self.false_cuts += 1,
            Some(at) if at <= until => self.reaction.push(at - from),
            _ => self.missed += 1,
        }
    }
    fn line(&self) -> String {
        let mut times = self.reaction.clone();
        times.sort_by(f32::total_cmp);
        let ms = |t: Option<&f32>| t.map_or("-".into(), |t| format!("{:.0} ms", t * 1_000.0));
        format!(
            "{} false, {} missed, reaction {} (slowest {})",
            self.false_cuts,
            self.missed,
            ms(times.get(times.len() / 2)),
            ms(times.last())
        )
    }
}

#[test]
fn a_voice_cuts_the_reply_and_the_reply_itself_does_not() {
    let (seconds, from) = (12, 6.0);
    let played = looped(&voice(HERMES, 0.0), seconds);
    let talk = voice(USER, 0.0);
    let until = from + talk.len() as f32 / RATE as f32;
    let headphones = Room {
        gain: -90.0,
        ..Room::LAPTOP
    };
    let (mut before, mut after) = (Tally::default(), Tally::default());
    let (mut echo_before, mut echo_after, mut runs) = (0, 0, 0);
    for (name, room, gains) in [
        ("laptop", Room::LAPTOP, &[-12.0, -6.0, 0.0, 6.0][..]),
        ("desk", Room::DESK, &[-12.0, -6.0, 0.0, 6.0]),
        ("headphones", headphones, &[-90.0]),
    ] {
        for &gain in gains {
            let echo = Room { gain, ..room }.echo(&played);
            let fan = noise(played.len(), -58.0);
            let alone = microphone(&[&echo, &fan]);
            let raw = cut_at(&alone, &played, false);
            let clean = cut_at(&alone, &played, true);
            let level = louder(power(&alone), power(&talk));
            println!("{name}, echo {level:+.0} dB to the user: cut {raw:?} -> {clean:?}");
            (echo_before, echo_after) = (
                echo_before + usize::from(raw.is_some()),
                echo_after + usize::from(clean.is_some()),
            );
            assert_eq!(clean, None, "{name} {gain}: Hermes interrupted itself");
            for loud in [-8.0, 0.0, 6.0] {
                runs += 1;
                let user = starting_at(&voice(USER, loud), from);
                let mic = microphone(&[&echo, &user, &fan]);
                before.add(cut_at(&mic, &played, false), from, until);
                after.add(cut_at(&mic, &played, true), from, until);
            }
        }
    }
    println!("nobody talks: {echo_before} -> {echo_after} of 9 replies cut by their own echo");
    println!("{runs} interruptions, before: {}", before.line());
    println!("{runs} interruptions, after:  {}", after.line());
    assert_eq!(after.false_cuts, 0);
    assert!(
        after.missed * 10 <= runs,
        "{} of {runs} missed",
        after.missed
    );
    assert!(after.missed <= before.missed);
}

#[test]
fn the_barge_in_setting_still_decides_how_loud_a_voice_must_be() {
    let played = looped(&voice(HERMES, 0.0), 10);
    let echo = Room::DESK.echo(&played);
    let user = starting_at(&voice(USER, -4.0), 5.0);
    let mic = microphone(&[&echo, &user, &noise(played.len(), -58.0)]);
    let cut = |multiplier: Option<f32>, barge_in: bool| {
        let mut rig = Rig::speaking();
        rig.0.set_prefs(VoicePrefs {
            barge_multiplier: multiplier,
            barge_in,
            ..VoicePrefs::default()
        });
        let mut cleaner = Cleaner::new();
        let frames = mic.as_chunks::<FRAME>().0.iter();
        frames
            .zip(played.as_chunks::<FRAME>().0)
            .filter_map(|(m, p)| {
                let frame = cleaner.push(m, p);
                frame.unwrap()
            })
            .any(|h| rig.0.frame(&h).contains(&Effect::StopSpeech))
    };
    assert!(cut(None, true));
    assert!(!cut(Some(30.0), true), "ten times the default");
    assert!(!cut(None, false), "turned off");
}

#[test]
fn a_loud_fan_no_longer_keeps_a_turn_from_ending() {
    // At this level the fan alone is above the old loudness mark.
    let fan = noise(12 * RATE, -28.0);
    let user = starting_at(&voice(USER, 6.0), 3.0);
    let mic = microphone(&[&fan, &user]);
    let silence = [0; FRAME];
    let mut rig = Rig::listening();
    let mut cleaner = Cleaner::new();
    let (mut started, mut ended) = (None, None);
    for (n, frame) in mic.as_chunks::<FRAME>().0.iter().enumerate() {
        let Some(heard) = cleaner.push(frame, &silence).unwrap() else {
            continue;
        };
        for effect in rig.0.frame(&heard) {
            match effect {
                Effect::StreamStart { .. } => started = started.or(Some(n as f32 / 100.0)),
                Effect::Transcribe { .. } => ended = ended.or(Some(n as f32 / 100.0)),
                _ => {}
            }
        }
    }
    let spoken_until = 3.0 + room::USER.len() as f32 / RATE as f32;
    println!("speech from 3.0 s to {spoken_until:.1} s: take {started:?} to {ended:?}");
    assert!(
        started.is_some_and(|t| (2.9..3.6).contains(&t)),
        "{started:?}"
    );
    let ended = ended.expect("the turn ends although the fan goes on");
    assert!(
        (spoken_until..spoken_until + 2.0).contains(&ended),
        "{ended}"
    );
}
