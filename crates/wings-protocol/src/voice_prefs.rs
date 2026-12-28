//! Voice conversation settings read from the gateway, matching Desktop `store/voice-prefs.ts`.
//!
//! `/api/config` merges defaults, so a value counts as chosen only when it differs from
//! `/api/config/defaults`. `/api/audio/voice-config` can carry provider keys: only its
//! capability flags are read and the reply is dropped.

use serde_json::Value;

use crate::api::Connection;
use crate::http_proxy::{HttpProxyClient, ProxyRequest};
use crate::tts::profile_query;
use crate::voice_text::StopPhrases;

const DEFAULT_SILENCE_MS: u64 = 1_250;
const BACKEND_SILENCE_SECONDS: f64 = 3.0;
const DEFAULT_ENDPOINT_MS: u64 = 600;
const DEFAULT_ENDPOINT_MAX_MS: u64 = 1_400;
const DEFAULT_MAX_RECORDING_SECS: u64 = 120;

/// How the gateway can show words while they are spoken.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LiveWords {
    /// Only the finished recording is transcribed.
    #[default]
    Off,
    /// The provider streams, and its final text is the transcript.
    Stream,
    /// Words are for display only; the recording is still transcribed at the end.
    Preview,
}

/// Settings one conversation or dictation runs with.
#[derive(Clone, Debug, PartialEq)]
pub struct VoicePrefs {
    pub stt_enabled: bool,
    pub stop: StopPhrases,
    pub barge_in: bool,
    /// `voice.barge_in_threshold_multiplier` when it is a positive number.
    pub barge_multiplier: Option<f32>,
    /// A user-chosen `voice.silence_duration`, which overrides adaptive timing.
    pub silence_override_ms: Option<u64>,
    pub endpoint_ms: u64,
    pub endpoint_max_ms: u64,
    /// Longest dictation in seconds; `0` means no limit.
    pub max_recording_secs: u64,
    pub conversation_words: LiveWords,
    pub dictation_words: LiveWords,
    /// Soft blips while the agent works during a conversation.
    pub thinking_sound: bool,
}

impl Default for VoicePrefs {
    fn default() -> Self {
        Self {
            stt_enabled: true,
            stop: StopPhrases::default(),
            barge_in: true,
            barge_multiplier: None,
            silence_override_ms: None,
            endpoint_ms: DEFAULT_ENDPOINT_MS,
            endpoint_max_ms: DEFAULT_ENDPOINT_MAX_MS,
            max_recording_secs: DEFAULT_MAX_RECORDING_SECS,
            conversation_words: LiveWords::Off,
            dictation_words: LiveWords::Off,
            thinking_sound: true,
        }
    }
}

fn number(raw: &Value) -> Option<f64> {
    match raw {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|v| v.is_finite() && *v > 0.0)
}

fn millis(raw: &Value, fallback: u64) -> u64 {
    number(raw).map_or(fallback, |v| v as u64)
}

fn live_words(stt: &Value, stream: &str, preview: &str) -> LiveWords {
    if stt[stream] == true {
        LiveWords::Stream
    } else if stt[preview] == true {
        LiveWords::Preview
    } else {
        LiveWords::Off
    }
}

impl VoicePrefs {
    /// Silence that ends a turn when no live transcript says whether it is finished.
    pub fn silence_ms(&self) -> u64 {
        self.silence_override_ms.unwrap_or(DEFAULT_SILENCE_MS)
    }

    /// Reads the loaded config, its defaults, and the voice capability flags.
    pub fn from_config(config: &Value, defaults: &Value, capabilities: &Value) -> Self {
        let (voice, base) = (&config["voice"], &defaults["voice"]);
        let usual = number(&base["silence_duration"]).unwrap_or(BACKEND_SILENCE_SECONDS);
        let silence = number(&voice["silence_duration"]).filter(|s| *s != usual);
        let stt = &capabilities["stt"];
        Self {
            stt_enabled: config["stt"]["enabled"] != false,
            stop: StopPhrases::from_config(&voice["stop_phrases"], &base["stop_phrases"]),
            barge_in: voice["barge_in"] != false,
            barge_multiplier: number(&voice["barge_in_threshold_multiplier"]).map(|v| v as f32),
            silence_override_ms: silence.map(|s| (s * 1_000.0) as u64),
            endpoint_ms: millis(&voice["endpoint_ms"], DEFAULT_ENDPOINT_MS),
            endpoint_max_ms: millis(&voice["endpoint_max_ms"], DEFAULT_ENDPOINT_MAX_MS),
            max_recording_secs: voice["max_recording_seconds"]
                .as_f64()
                .map_or(DEFAULT_MAX_RECORDING_SECS, |v| v.max(0.0).ceil() as u64),
            conversation_words: live_words(stt, "streaming_conversation", "preview_conversation"),
            dictation_words: live_words(stt, "streaming", "preview"),
            thinking_sound: voice["thinking_sound"] != false,
        }
    }
}

/// Loads the settings for `profile`. Whatever cannot be read keeps its default. Blocks.
pub fn fetch_voice_prefs(conn: &Connection, profile: Option<&str>) -> VoicePrefs {
    let get = |path: &str| -> Value {
        let read = || {
            let request = ProxyRequest {
                method: "GET".into(),
                path: path.into(),
                query: profile_query(profile).ok()?,
                ..Default::default()
            };
            let reply = HttpProxyClient::new(conn.clone())
                .ok()?
                .forward(&request)
                .ok()?;
            (reply.status == 200)
                .then(|| serde_json::from_slice(&reply.body).ok())
                .flatten()
        };
        read().unwrap_or_default()
    };
    VoicePrefs::from_config(
        &get("/api/config"),
        &get("/api/config/defaults"),
        &get("/api/audio/voice-config"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn untouched_config_keeps_desktop_timing_and_changed_values_win() {
        let defaults = json!({"voice": {"silence_duration": 3.0, "stop_phrases": ["stop"]}});
        let same = VoicePrefs::from_config(&defaults, &defaults, &Value::Null);
        assert_eq!(same, VoicePrefs::default());
        assert_eq!(same.silence_ms(), 1_250);

        let config = json!({"stt": {"enabled": false}, "voice": {
            "silence_duration": 2, "stop_phrases": [], "barge_in": false,
            "barge_in_threshold_multiplier": 1.5, "endpoint_ms": 400,
            "endpoint_max_ms": true, "max_recording_seconds": 0, "thinking_sound": false
        }});
        let caps = json!({"stt": {"streaming_conversation": true, "preview": true}});
        let p = VoicePrefs::from_config(&config, &defaults, &caps);
        assert_eq!((p.silence_ms(), p.endpoint_ms), (2_000, 400));
        assert_eq!(p.endpoint_max_ms, DEFAULT_ENDPOINT_MAX_MS);
        assert!(!p.thinking_sound);
        assert_eq!((p.stt_enabled, p.barge_in), (false, false));
        assert_eq!((p.barge_multiplier, p.max_recording_secs), (Some(1.5), 0));
        assert_eq!(p.stop, StopPhrases::Off);
        assert_eq!(p.conversation_words, LiveWords::Stream);
        assert_eq!(p.dictation_words, LiveWords::Preview);
    }
}
