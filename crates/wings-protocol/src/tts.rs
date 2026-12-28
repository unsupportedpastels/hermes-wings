//! Read-aloud transport: TTS engine leases (`POST /api/audio/tts-lease`) and streamed speech
//! (`WS /api/audio/speak-stream`, text in, mono signed 16-bit PCM out).
//!
//! Calls block, so callers run them on a worker thread. A gateway that cannot stream this voice
//! answers [`SpeakOutcome::Fallback`]; `speech_clip.rs` then fetches encoded audio.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use url::form_urlencoded;

use crate::api::Connection;
use crate::http_proxy::{
    HttpProxyClient, ProxyError, ProxyRequest, ScopedWsTicket, ScopedWsTicketRequest,
};
use crate::ws_tunnel::{
    UpstreamWsStream, WsMessage, open_upstream_ws, open_upstream_ws_with_ticket_only,
    open_upstream_ws_with_token, resolve_socket_path,
};

/// Lease name shared by every window, since read-aloud follows one saved preference.
pub const READ_ALOUD_LEASE: &str = "desktop:read-aloud";
/// Largest reply accepted for one speech stream.
pub const MAX_SPEAK_TEXT_BYTES: usize = 1024 * 1024;

const TTS_LEASE_PATH: &str = "/api/audio/tts-lease";
const SPEAK_SOCKET: &str = "speak-stream";
/// Offered beside the ticket: the only protocol the gateway echoes back.
const GATEWAY_PROTOCOL: &str = "hermes-gateway-v1";
const TICKET_PROTOCOL_PREFIX: &str = "hermes-gateway-ticket.";
const CANCEL_POLL: Duration = Duration::from_millis(50);
/// Longest silence from the gateway: a cold local engine can load before the first frame.
const IDLE_TIMEOUT: Duration = Duration::from_secs(180);
const SAMPLE_RATES: std::ops::RangeInclusive<u32> = 8_000..=192_000;
const MAX_TURN_OUTCOME_VIEWS: usize = 256;

/// Monotonic per-view turn-outcome stamps used to distinguish normal completions
/// from stopped, interrupted, or errored turns across shared protocol clients.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TurnOutcomeEpoch {
    /// Stamp of the newest normal completion recorded for the view.
    pub completed: u64,
    /// Stamp of the newest stop, interruption, or error recorded for the view.
    pub interrupted: u64,
}

static TURN_OUTCOME_SEQ: AtomicU64 = AtomicU64::new(1);

fn turn_outcomes() -> &'static Mutex<HashMap<u64, TurnOutcomeEpoch>> {
    static MAP: OnceLock<Mutex<HashMap<u64, TurnOutcomeEpoch>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn stamp_turn_outcome(view_id: u64, interrupted: bool) {
    let stamp = TURN_OUTCOME_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut map = turn_outcomes().lock().unwrap_or_else(|e| e.into_inner());
    if !map.contains_key(&view_id)
        && map.len() >= MAX_TURN_OUTCOME_VIEWS
        && let Some(&oldest) = map
            .iter()
            .min_by_key(|(_, e)| e.completed.max(e.interrupted))
            .map(|(k, _)| k)
    {
        map.remove(&oldest);
    }
    let entry = map.entry(view_id).or_default();
    if interrupted {
        entry.interrupted = stamp;
    } else {
        entry.completed = stamp;
    }
}

/// Records that the active turn on `view_id` finished normally.
pub fn note_turn_completed(view_id: u64) {
    stamp_turn_outcome(view_id, false);
}

/// Records that the active turn on `view_id` was stopped, interrupted, or failed.
pub fn note_turn_interrupted(view_id: u64) {
    stamp_turn_outcome(view_id, true);
}

/// Returns whether a `message.complete` payload represents an interrupted, paused, or failed turn.
pub fn turn_payload_interrupted(payload: &Value) -> bool {
    let status = payload["status"].as_str().unwrap_or_default().trim();
    let outcome = payload["outcome"].as_str().unwrap_or_default().trim();
    let has_error = !payload["error"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .is_empty();
    has_error
        || payload["paused"] == true
        || matches!(
            status,
            "error" | "interrupted" | "aborted" | "cancelled" | "canceled" | "stopped" | "failed"
        )
        || matches!(
            outcome,
            "error" | "interrupted" | "aborted" | "cancelled" | "canceled" | "stopped" | "failed"
        )
}

/// Records a `message.complete` payload's outcome for `view_id`.
pub fn note_turn_payload_outcome(view_id: u64, payload: &Value) {
    stamp_turn_outcome(view_id, turn_payload_interrupted(payload));
}

/// Returns the newest recorded turn-outcome epoch for `view_id`.
pub fn turn_outcome_epoch(view_id: u64) -> TurnOutcomeEpoch {
    let map = turn_outcomes().lock().unwrap_or_else(|e| e.into_inner());
    map.get(&view_id).copied().unwrap_or_default()
}

/// `200 OK` reply of `POST /api/audio/tts-lease`. A failed warm-up is reported in `error`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct TtsLeaseResult {
    pub ok: bool,
    pub lease: String,
    pub active: bool,
    pub action: Option<String>,
    pub error: Option<String>,
}

/// Frames delivered while a reply is synthesized.
#[derive(Clone, PartialEq, Eq)]
pub enum SpeakEvent {
    /// Sent once, before the first PCM chunk.
    Start { sample_rate: u32 },
    /// Mono signed 16-bit samples.
    Pcm(Vec<i16>),
}

impl fmt::Debug for SpeakEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Start { sample_rate } => write!(f, "Start({sample_rate})"),
            Self::Pcm(samples) => write!(f, "Pcm({} samples)", samples.len()),
        }
    }
}

/// Text for one speech stream, in the order it is spoken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpeakInput {
    Text(String),
    /// The reply is complete.
    End,
}

/// How a speech stream finished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpeakOutcome {
    /// The whole reply was streamed.
    Completed,
    /// `cancel` was set; the gateway was told to stop.
    Canceled,
    /// The gateway produced no audio, with its reason when it gave one.
    Fallback(String),
}

pub(crate) fn profile_query(profile: Option<&str>) -> Result<Option<String>, ProxyError> {
    let Some(p) = profile.map(str::trim).filter(|p| !p.is_empty()) else {
        return Ok(None);
    };
    if p.len() > 256 || p.contains("..") || p.contains(['/', '\\']) || p.contains(char::is_control)
    {
        return Err(ProxyError::InvalidRequest("bad profile"));
    }
    let mut query = form_urlencoded::Serializer::new(String::new());
    query.append_pair("profile", p);
    Ok(Some(query.finish()))
}

/// Acquires (`active`) or releases a TTS engine lease for `profile`.
pub fn set_tts_lease(
    conn: &Connection,
    profile: Option<&str>,
    lease: &str,
    active: bool,
) -> Result<TtsLeaseResult, ProxyError> {
    if lease.trim().is_empty() {
        return Err(ProxyError::InvalidRequest("lease is required"));
    }
    let request = ProxyRequest {
        method: "POST".into(),
        path: TTS_LEASE_PATH.into(),
        query: profile_query(profile)?,
        content_type: Some("application/json".into()),
        body: json!({ "lease": lease, "active": active })
            .to_string()
            .into_bytes(),
        ..Default::default()
    };
    let resp = HttpProxyClient::new(conn.clone())?.forward(&request)?;
    if resp.status != 200 {
        return Err(ProxyError::HttpStatus(resp.status));
    }
    serde_json::from_slice(&resp.body)
        .map_err(|_| ProxyError::InvalidResponse("invalid tts-lease reply"))
}

/// Opens an audio socket with a ticket minted for it. A gateway that mints none is dialed with
/// the connection's own credential.
pub(crate) fn open_audio_socket(
    conn: &Connection,
    socket: &str,
    profile: Option<&str>,
    extra: &[(&str, &str)],
) -> Result<UpstreamWsStream, ProxyError> {
    let mut query = form_urlencoded::Serializer::new(profile_query(profile)?.unwrap_or_default());
    query.extend_pairs(extra);
    let query = Some(query.finish()).filter(|q| !q.is_empty());
    let path = resolve_socket_path(socket, None)?;
    let scope = ScopedWsTicketRequest {
        socket: socket.into(),
        profile: profile.map(|p| p.trim().to_owned()),
        ..Default::default()
    };
    match HttpProxyClient::new(conn.clone())?.mint_scoped_ws_ticket_outcome(&scope) {
        Ok(ScopedWsTicket::Issued(ticket)) => {
            let ticket = format!("{TICKET_PROTOCOL_PREFIX}{ticket}");
            let protocols = [GATEWAY_PROTOCOL.to_owned(), ticket];
            open_upstream_ws_with_ticket_only(conn, &path, query.as_deref(), &protocols)
        }
        Ok(ScopedWsTicket::Unavailable(_)) | Err(ProxyError::HttpStatus(401 | 403..=405)) => {
            if conn.oauth {
                open_upstream_ws(conn, &path, query.as_deref(), &[])
            } else {
                open_upstream_ws_with_token(conn, &path, query.as_deref(), &[])
            }
        }
        Err(err) => Err(err),
    }
}

/// Reassembles little-endian samples across frame boundaries.
#[derive(Default)]
struct PcmDecoder {
    carry: Option<u8>,
}

impl PcmDecoder {
    fn push(&mut self, bytes: &[u8]) -> Vec<i16> {
        let mut out = Vec::with_capacity(bytes.len() / 2 + 1);
        for &b in bytes {
            match self.carry.take() {
                Some(low) => out.push(i16::from_le_bytes([low, b])),
                None => self.carry = Some(b),
            }
        }
        out
    }
}

/// Speaks what `input` hands over, passing the stream's rate and PCM to `on_event` as they arrive.
/// `input` is asked again and again until it returns [`SpeakInput::End`]. Setting `cancel` is
/// barge-in: the gateway is told to stop and no further event is delivered.
pub fn speak_stream(
    conn: &Connection,
    profile: Option<&str>,
    input: &mut dyn FnMut() -> Option<SpeakInput>,
    cancel: &AtomicBool,
    on_event: impl FnMut(SpeakEvent),
) -> Result<SpeakOutcome, ProxyError> {
    if cancel.load(Ordering::Acquire) {
        return Ok(SpeakOutcome::Canceled);
    }
    let socket = open_audio_socket(conn, SPEAK_SOCKET, profile, &[])?;
    pump(&socket, input, cancel, IDLE_TIMEOUT, on_event)
}

fn pump(
    socket: &UpstreamWsStream,
    input: &mut dyn FnMut() -> Option<SpeakInput>,
    cancel: &AtomicBool,
    idle: Duration,
    mut on_event: impl FnMut(SpeakEvent),
) -> Result<SpeakOutcome, ProxyError> {
    const CLOSED: ProxyError = ProxyError::Transport("speech stream closed early");
    let send = |v: Value| socket.outbound.send(WsMessage::Text(v.to_string()));
    let mut ended = false;
    let (mut decoder, mut started, mut last) = (PcmDecoder::default(), false, Instant::now());
    loop {
        if cancel.load(Ordering::Acquire) {
            let _ = send(json!({ "stop": true }));
            let _ = socket.outbound.send(WsMessage::Close(None));
            return Ok(SpeakOutcome::Canceled);
        }
        while !ended && let Some(next) = input() {
            let frame = match next {
                SpeakInput::Text(text) if text.len() > MAX_SPEAK_TEXT_BYTES => {
                    return Err(ProxyError::InvalidRequest("too much to speak"));
                }
                SpeakInput::Text(text) => json!({ "text": text }),
                SpeakInput::End => json!({ "done": true }),
            };
            ended = frame["done"] == true;
            last = Instant::now();
            send(frame).map_err(|_| CLOSED)?;
        }
        let message = match socket.inbound.recv_timeout(CANCEL_POLL) {
            Ok(message) => message?,
            // While the reply is still being written the gateway owes nothing.
            Err(RecvTimeoutError::Timeout) if !ended || last.elapsed() < idle => continue,
            Err(RecvTimeoutError::Timeout) => {
                return Err(ProxyError::Transport("speech stream timed out"));
            }
            Err(RecvTimeoutError::Disconnected) => return Err(CLOSED),
        };
        match message {
            WsMessage::Binary(bytes) => {
                last = Instant::now();
                if !started {
                    return Err(ProxyError::InvalidResponse(
                        "speech audio before its format",
                    ));
                }
                let samples = decoder.push(&bytes);
                if !samples.is_empty() {
                    on_event(SpeakEvent::Pcm(samples));
                }
            }
            WsMessage::Text(raw) => {
                last = Instant::now();
                let frame: Value = serde_json::from_str(&raw)
                    .map_err(|_| ProxyError::InvalidResponse("invalid speech frame"))?;
                match frame["type"].as_str() {
                    Some("start") if !started => {
                        let rate = frame["sample_rate"]
                            .as_u64()
                            .and_then(|r| u32::try_from(r).ok())
                            .filter(|r| SAMPLE_RATES.contains(r));
                        let mono = frame["channels"].as_u64().unwrap_or(1) == 1;
                        let (Some(sample_rate), true) = (rate, mono) else {
                            return Err(ProxyError::InvalidResponse("unsupported speech format"));
                        };
                        started = true;
                        on_event(SpeakEvent::Start { sample_rate });
                    }
                    Some("end") => return Ok(SpeakOutcome::Completed),
                    Some("fallback") => {
                        let reason = frame["error"].as_str().unwrap_or_default();
                        return Ok(SpeakOutcome::Fallback(reason.trim().to_owned()));
                    }
                    _ => {}
                }
            }
            WsMessage::Close(_) => return Err(CLOSED),
            WsMessage::Ping(_) | WsMessage::Pong(_) => {}
        }
    }
}

#[cfg(test)]
#[path = "tts_tests.rs"]
mod tests;
