//! Voice wake-word RPCs (`wake.*`) and the `wake.detected` event.
//!
//! The gateway runs the detector and leases it to the socket that called `wake.start`; any other
//! socket gets `not_owner`. [`WakeWordState`] therefore remembers the agent slot that armed it and
//! every later call uses that slot, whichever agent is on screen.
use super::super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::marker::PhantomData;

/// Surface name this client arms as.
pub const WAKE_SURFACE: &str = "gui";
/// Sample rate the detector accepts.
pub const WAKE_SAMPLE_RATE: u32 = 16_000;
/// Largest decoded PCM payload the gateway accepts per `wake.feed` (2 s).
pub const MAX_WAKE_FEED_BYTES: usize = 64_000;

type Reply = async_channel::Receiver<Result<Value, String>>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct WakeStartParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persist: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_capture: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persist_if: Option<String>,
}

/// A wake phrase the detector will not answer to, and why.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct WakeUnheardPhrase {
    pub phrase: String,
    pub profile: String,
    pub reason: String,
    pub taken_by: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct WakeStartResult {
    pub started: bool,
    pub reason: Option<String>,
    pub hint: Option<String>,
    pub phrase: Option<String>,
    pub provider: Option<String>,
    pub owner_surface: Option<String>,
    pub enabled_persisted: Option<bool>,
    pub persist_error: Option<String>,
    pub persist_if: Option<String>,
    pub capture: Option<String>,
    pub sample_rate: Option<u32>,
    pub frame_length: Option<u32>,
    pub unheard: Option<Vec<WakeUnheardPhrase>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct WakeStopResult {
    pub stopped: bool,
    #[serde(default)]
    pub disabled_persisted: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct WakePauseResult {
    pub paused: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct WakeResumeResult {
    pub resumed: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct WakeFeedResult {
    pub fed: bool,
    pub reason: Option<String>,
}

/// Diagnostics for the gateway's configured microphone.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct WakeInputDevice {
    pub selector: Option<Value>,
    pub name: Option<String>,
    pub error: Option<String>,
    pub max_input_channels: Option<i64>,
    pub default_samplerate: Option<f64>,
    pub hostapi_index: Option<i64>,
    pub hostapi: Option<String>,
}

/// `enabled` is the saved setting; `listening` is this connection's own armed detector.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct WakeStatusResult {
    pub listening: bool,
    pub available: bool,
    pub enabled: bool,
    #[serde(default)]
    pub owned_by_caller: bool,
    pub owner_surface: Option<String>,
    pub phrase: Option<String>,
    pub provider: Option<String>,
    pub configured_surface: Option<String>,
    pub input_device: Option<WakeInputDevice>,
    pub hint: Option<String>,
    #[serde(default)]
    pub audio_silent: bool,
    pub engine_error: Option<String>,
    pub capture: Option<String>,
    #[serde(default)]
    pub local_input_available: bool,
    pub sample_rate: Option<u32>,
    pub frame_length: Option<u32>,
    pub unheard: Option<Vec<WakeUnheardPhrase>>,
}

/// Whether a `capture` mode expects this client to stream its microphone with `wake.feed`.
pub fn is_client_capture(capture: Option<&str>) -> bool {
    capture.is_some_and(|mode| {
        ["client", "remote", "external"]
            .iter()
            .any(|m| mode.trim().eq_ignore_ascii_case(m))
    })
}

/// `wake.detected` payload.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct WakeDetected {
    #[serde(default)]
    pub phrase: String,
    /// Agent whose phrase was heard, when it has its own.
    pub profile: Option<String>,
    #[serde(default)]
    pub start_new_session: bool,
}

/// Listener ownership and the last unconsumed detection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WakeWordState {
    home: Option<u64>,
    detected: Option<WakeDetected>,
}

impl WakeWordState {
    /// Agent slot whose socket holds (or is asking for) the listener.
    pub const fn home(&self) -> Option<u64> {
        self.home
    }
    /// Takes the pending detection, if a wake phrase fired since the last call.
    pub fn take_detected(&mut self) -> Option<WakeDetected> {
        self.detected.take()
    }
    /// Forgets the listener after a stop, a refused start, or a lost connection.
    pub fn release(&mut self) {
        *self = Self::default();
    }
}

/// Typed reply to a `wake.*` call.
pub struct WakeReply<T> {
    rx: Reply,
    kind: PhantomData<fn() -> T>,
}

impl<T: DeserializeOwned> WakeReply<T> {
    const fn new(rx: Reply) -> Self {
        Self {
            rx,
            kind: PhantomData,
        }
    }
    /// Waits for the gateway's reply.
    pub async fn recv(self) -> Result<T, String> {
        let value = self
            .rx
            .recv()
            .await
            .map_err(|_| "The gateway connection closed.".to_owned())??;
        serde_json::from_value(value)
            .map_err(|_| "The gateway sent an unexpected wake word reply.".to_owned())
    }
}

fn refused(msg: &str) -> Reply {
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(Err(msg.to_owned()));
    rx
}

impl Client {
    /// Calls `method` on the listener's socket, or on the current agent's when none is armed.
    fn wake_rpc(&mut self, method: &'static str, params: Value) -> Reply {
        let current = self.slot;
        if !self.activate(self.wake.word.home.unwrap_or(current)) {
            return refused("The wake word connection is gone.");
        }
        let profile = self.profile().to_owned();
        let rx = self.agent_rpc(Some(&profile), method, params);
        self.activate(current);
        rx
    }

    /// Whether the socket holding the listener is still online.
    pub fn wake_listener_online(&self) -> bool {
        self.wake.word.home.is_some_and(|home| {
            if home == self.slot {
                self.phase == Phase::Online
            } else {
                self.parked
                    .get(&home)
                    .is_some_and(|a| a.phase == Phase::Online)
            }
        })
    }

    /// Reads availability, the saved setting, and this connection's listener state.
    pub fn wake_status(&mut self) -> WakeReply<WakeStatusResult> {
        WakeReply::new(self.wake_rpc("wake.status", json!({ "surface": WAKE_SURFACE })))
    }

    /// Arms the listener and makes the current agent's socket its home.
    pub fn wake_start(&mut self, params: &WakeStartParams) -> WakeReply<WakeStartResult> {
        if !self.wake_listener_online() {
            self.wake.word.release();
            self.wake.word.home = (self.phase == Phase::Online).then_some(self.slot);
        }
        let params = serde_json::to_value(params).unwrap_or_else(|_| json!({}));
        WakeReply::new(self.wake_rpc("wake.start", params))
    }

    /// Stops the listener; `persist` also saves the setting as off.
    pub fn wake_stop(&mut self, persist: bool) -> WakeReply<WakeStopResult> {
        let params = if persist {
            json!({ "persist": true })
        } else {
            json!({})
        };
        WakeReply::new(self.wake_rpc("wake.stop", params))
    }

    /// Releases the gateway's microphone while this client records.
    pub fn wake_pause(&mut self) -> WakeReply<WakePauseResult> {
        WakeReply::new(self.wake_rpc("wake.pause", json!({})))
    }

    /// Reclaims the microphone after [`Self::wake_pause`] or a detection.
    pub fn wake_resume(&mut self) -> WakeReply<WakeResumeResult> {
        WakeReply::new(self.wake_rpc("wake.resume", json!({})))
    }

    /// Sends 16 kHz mono samples to a listener armed with client capture.
    pub fn wake_feed(&mut self, samples: &[i16]) -> WakeReply<WakeFeedResult> {
        if samples.is_empty() || samples.len() > MAX_WAKE_FEED_BYTES / 2 {
            return WakeReply::new(refused("Wake word audio must be 1 to 32000 samples."));
        }
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let params = json!({ "pcm": STANDARD.encode(bytes), "sample_rate": WAKE_SAMPLE_RATE });
        WakeReply::new(self.wake_rpc("wake.feed", params))
    }

    /// Records `wake.detected` when it arrives on the listener's own socket.
    pub fn wake_word_event(&mut self, method: &str, params: &Value) {
        if method == "event"
            && params["type"] == "wake.detected"
            && self.phase == Phase::Online
            && self.wake.word.home == Some(self.slot)
        {
            self.wake.word.detected = serde_json::from_value(params["payload"].clone()).ok();
        }
    }
}

#[cfg(test)]
#[path = "wake_word_tests.rs"]
mod tests;
