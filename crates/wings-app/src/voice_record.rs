//! The recording half of dictation: frames, live words, the length limit, and a device that
//! goes away.

use super::*;
use crate::voice_io::stream_mode;
use crate::voice_mic::{MicFault, MicFrame, frame_level};

/// Records from an open microphone until dictation is turned off or reaches its limit.
pub(super) fn record(ws: &mut Ws, mic: Mic, cx: &mut Cx<'_>) {
    let (vgen, frames) = (ws.voice.generation, mic.frames.clone());
    clear_words(ws);
    ws.voice.recorder = Some(Capture {
        _mic: mic,
        pcm: Vec::new(),
        limit: usize::MAX,
        live: None,
    });
    cx.spawn(async move |weak, cx| {
        loop {
            let frame = Mic::next_frame(&frames).await;
            let on = weak.update(cx, |ws, cx| on_frame(ws, vgen, frame, cx));
            if !on.unwrap_or(false) {
                return;
            }
        }
    })
    .detach();
    let Some(route) = ws
        .voice
        .target
        .as_ref()
        .and_then(|t| t.route(ws))
        .or_else(|| Route::of(ws))
    else {
        return;
    };
    let prefs = io(cx).prefs(route.clone());
    cx.spawn(async move |weak, cx| {
        let Ok(prefs) = prefs.recv().await else {
            return;
        };
        let _ = weak.update(cx, |ws, cx| {
            let io = io(cx);
            let Some(rec) = ws.voice.recording(vgen) else {
                return;
            };
            let secs = usize::try_from(prefs.max_recording_secs).unwrap_or(0);
            if secs > 0 {
                rec.limit = secs.saturating_mul(VOICE_SAMPLE_RATE_HZ as usize);
            }
            let mode = stream_mode(prefs.dictation_words, false).filter(|_| prefs.stt_enabled);
            let Some(mode) = mode else {
                return;
            };
            let (tx, words) = async_channel::unbounded();
            let live = io.stream(route, mode, tx);
            live.push(rec.pcm.clone());
            rec.live = Some(live);
            show_words(vgen, words, cx);
        });
    })
    .detach();
}

fn show_words(vgen: u64, words: async_channel::Receiver<String>, cx: &Cx<'_>) {
    cx.spawn(async move |weak, cx| {
        while let Ok(text) = words.recv().await {
            let shown = weak.update(cx, |ws, cx| {
                // They stay up while the final transcript is made, then give way to it.
                let same_target = ws.voice.target.as_ref().is_some_and(|t| t.matches(ws));
                let current = same_target
                    && (ws.voice.recording(vgen).is_some()
                        || ws.voice.in_flight_gen == Some(vgen.wrapping_add(1)));
                if current {
                    room::set_words(ws, text);
                    cx.notify();
                }
                current
            });
            if !shown.unwrap_or(false) {
                return;
            }
        }
    })
    .detach();
}

pub(super) fn on_frame(ws: &mut Ws, vgen: u64, frame: MicFrame, cx: &mut Cx<'_>) -> bool {
    if ws.voice.target.as_ref().is_some_and(|t| !t.matches(ws)) {
        cancel_dictation(ws, cx);
        return false;
    }
    let Some(rec) = ws.voice.recording(vgen) else {
        return false;
    };
    match frame {
        Ok(heard) => {
            let level = frame_level(&heard);
            let samples = heard.samples;
            if let Some(live) = &rec.live {
                live.push(samples.clone());
            }
            rec.pcm.extend(&samples);
            let full = rec.pcm.len() >= rec.limit;
            room::push_level(ws, level);
            cx.notify();
            if full {
                finish_recording(ws, cx);
            }
            !full
        }
        Err(MicFault::Slept) => {
            cancel_dictation(ws, cx);
            false
        }
        // The device went away: keep what it heard.
        Err(MicFault::Device(err)) => {
            let msg = audio_in_error_message(err);
            if rec.pcm.is_empty() {
                cancel_dictation(ws, cx);
            } else {
                finish_recording(ws, cx);
            }
            warn(ws, TITLE, &msg, cx);
            false
        }
    }
}
