use super::*;
use crate::audio_ref::{OUT_RATE, new_output};
use crate::audio_track::Sinc;
use crate::voice_sim::*;
use std::sync::Mutex;

const MS: u64 = 1_000_000;
/// Every output in the process is part of the reference, so these tests take turns.
static TURN: Mutex<()> = Mutex::new(());

/// Two devices with clocks of their own: a loudspeaker and a microphone that hears it.
struct Scene {
    /// How much faster the loudspeaker's clock runs, in parts per million.
    ppm: f64,
    /// Milliseconds the microphone hands over at once.
    burst: usize,
    room: Room,
    seconds: usize,
    /// From here on the loudspeaker is another device, with this delay in ms.
    switch: Option<(f64, usize)>,
}

const PLAIN: Scene = Scene {
    ppm: 0.0,
    burst: 10,
    room: Room::DESK,
    seconds: 14,
    switch: None,
};

/// What one part of a run sounded like before and after cleaning, in dB between them.
fn removed(raw: &[i16], heard: &Heard, from: f64, to: f64) -> f64 {
    let at = |t: f64| (t * RATE as f64) as usize;
    let part = at(from)..at(to).min(heard.clean.len());
    louder(power(&raw[part.clone()]), power(&heard.clean[part]))
}

impl Scene {
    /// Runs the real path: output track, reference, capture track, cleaner.
    fn run(&self) -> (Vec<i16>, Heard) {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let spoken = looped(&voice(HERMES, 0.0), self.seconds);
        // The samples as sent to the loudspeaker, at its rate.
        let up = Sinc::new(RATE as u32, OUT_RATE);
        let source = |n: i64| usize::try_from(n).ok().and_then(|n| spoken.get(n));
        let sent: Vec<i16> = (0..self.seconds * OUT_RATE as usize)
            .map(|n| up.at(n as f64 / 3.0, |i| source(i).map_or(0.0, |&s| f32::from(s))) as i16)
            .collect();
        // The same sound as the microphone's clock sees it.
        let (down, rate) = (
            Sinc::new(OUT_RATE, RATE as u32),
            3.0 * (1.0 + self.ppm / 1e6),
        );
        let get = |n: i64| usize::try_from(n).ok().and_then(|n| sent.get(n));
        let aired: Vec<i16> = (0..self.seconds * RATE)
            .map(|n| down.at(n as f64 * rate, |i| get(i).map_or(0.0, |&s| f32::from(s))) as i16)
            .collect();
        let mut echo = self.room.echo(&aired);
        if let Some((at, delay_ms)) = self.switch {
            let other = Room {
                delay_ms,
                ..Room::LAPTOP
            };
            let at = (at * RATE as f64) as usize;
            echo[at..].copy_from_slice(&other.echo(&aired)[at..]);
        }
        let mic = microphone(&[&echo, &noise(echo.len(), -65.0)]);

        let (output, inlet) = (new_output(), Inlet::new());
        let (mut reader, mut all) = (Reader::new(None), Heard::default());
        let (mut sent_to, mut seed) = (0, 5);
        let start = now_ns();
        for ms in 0..self.seconds * 1_000 {
            let now = start + ms as u64 * MS;
            // Devices are late by up to 2 ms.
            let mut late = || ((random(&mut seed) + 1.0) * MS as f32) as u64;
            let due = (ms as f64 * f64::from(OUT_RATE) / 1e3 * (1.0 + self.ppm / 1e6)) as usize;
            while sent_to + 960 <= due.min(sent.len()) {
                output.write(sent[sent_to..sent_to + 960].iter().copied(), now + late());
                sent_to += 960;
            }
            if ms % self.burst == 0 && ms > 0 {
                let part = (ms - self.burst) * 16..ms * 16;
                inlet.track.write(mic[part].iter().copied(), now + late());
                while reader.waiting(&inlet) {
                    if let Some(heard) = reader.step(&inlet) {
                        all.samples.extend(heard.samples);
                        all.clean.extend(heard.clean);
                        all.speech.extend(heard.speech);
                    }
                }
            }
        }
        (mic, all)
    }
}

#[test]
fn two_devices_with_their_own_clocks_still_cancel() {
    println!("clock difference, burst | reduction after 4 s, after 9 s | speech");
    for (ppm, burst) in [(0.0, 10), (60.0, 20), (-200.0, 20), (300.0, 10)] {
        let (mic, heard) = Scene {
            ppm,
            burst,
            ..PLAIN
        }
        .run();
        let (early, late) = (
            removed(&mic, &heard, 4.0, 8.0),
            removed(&mic, &heard, 9.0, 13.0),
        );
        let loud = |w: usize| power(&heard.clean[w * WINDOW..][..WINDOW]).sqrt() >= 215.0;
        let windows = 4 * RATE / WINDOW..heard.speech.len();
        let total = windows.len() as f32;
        let speech = windows
            .filter(|&w| heard.speech[w] >= 0.5 && loud(w))
            .count() as f32
            / total;
        println!("{ppm:+} ppm, {burst} ms | {early:.1} dB, {late:.1} dB | {speech:.2}");
        assert!(
            early > 15.0 && late > 15.0,
            "{ppm} ppm: {early:.1}, {late:.1} dB"
        );
        assert!(speech < 0.06, "{ppm} ppm: {speech}");
    }
}

#[test]
fn another_loudspeaker_in_the_middle_of_a_call_is_learned() {
    let scene = Scene {
        switch: Some((7.0, 230)),
        ..PLAIN
    };
    let (mic, heard) = scene.run();
    let (before, after) = (
        removed(&mic, &heard, 4.0, 7.0),
        removed(&mic, &heard, 10.0, 13.5),
    );
    println!("before the switch {before:.1} dB, three seconds after it {after:.1} dB");
    assert!(before > 15.0 && after > 15.0, "{before:.1} {after:.1}");
}

fn tone(samples: usize) -> impl ExactSizeIterator<Item = i16> {
    (0..samples).map(|i| (i % 50) as i16 * 100)
}

fn take(reader: &mut Reader, inlet: &Inlet, samples: usize) -> Vec<Heard> {
    inlet.write(tone(samples));
    let mut out = Vec::new();
    while reader.waiting(inlet) {
        out.extend(reader.step(inlet));
    }
    out
}

#[test]
fn a_canceller_that_cannot_keep_up_lets_the_raw_sound_through() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let (inlet, mut reader) = (Inlet::new(), Reader::new(None));
    assert!(
        take(&mut reader, &inlet, 1_600)
            .iter()
            .all(|h| !h.clean.is_empty())
    );
    // A second arrives at once: too much to clean in time, and none of it may be lost.
    let late = take(&mut reader, &inlet, RATE);
    assert!(late[0].clean.is_empty() && late[0].speech.is_empty());
    let got: usize = late.iter().map(|h| h.samples.len()).sum();
    assert!(got > RATE - 2 * WINDOW * 5, "{got}");
    assert!(late.iter().all(|h| h.samples.len().is_multiple_of(WINDOW)));
    // It cleans again once it has caught up.
    let next = take(&mut reader, &inlet, 3_200);
    assert!(!next.last().unwrap().clean.is_empty());
    assert_eq!(reader.failures, 1, "one slow moment counts once");
    // Falling behind over and over ends the attempts for this microphone.
    for _ in 0..GIVE_UP {
        take(&mut reader, &inlet, RATE);
    }
    assert!(
        take(&mut reader, &inlet, 3_200)
            .iter()
            .all(|h| h.clean.is_empty())
    );
}

#[test]
fn a_lost_microphone_says_why_after_its_last_sound() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let inlet = Arc::new(Inlet::new());
    let mut capture = VoiceCapture {
        _device: None,
        inlet: Arc::clone(&inlet),
        reader: Reader::new(None),
    };
    assert_eq!(capture.next(Duration::ZERO), Ok(None));
    inlet.write(tone(WINDOW * 2 + FRAME));
    inlet.fail(AudioInError::Backend(-7));
    assert!(matches!(capture.next(Duration::ZERO), Ok(Some(_))));
    assert_eq!(capture.next(Duration::ZERO), Err(AudioInError::Backend(-7)));
    drop(capture);
    assert!(inlet.is_closed(), "the backend is told to stop");
    assert_eq!(VoiceCapture::open().err(), Some(AudioInError::Denied));
}

#[test]
fn recordings_are_kept_only_where_the_user_asked() {
    assert!(Debug::from_env().is_none(), "off by default");
    let dir = std::env::temp_dir().join(format!("wings-voice-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut debug = Debug::new(dir.clone());
    debug.add(&[1; FRAME], &[2; FRAME], Some(&Heard::raw(vec![3; 512])));
    drop(debug);
    let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
    files.sort_by_key(|f| f.file_name());
    let sizes: Vec<u64> = files.iter().map(|f| f.metadata().unwrap().len()).collect();
    assert_eq!(sizes, [44 + 1_024, 44 + 320, 44 + 320]);
    #[cfg(unix)]
    for file in &files {
        let mode = std::os::unix::fs::PermissionsExt::mode(&file.metadata().unwrap().permissions());
        assert_eq!(mode & 0o777, 0o600);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
