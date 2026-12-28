//! Live speech-to-text over `WS /api/audio/transcribe-stream`: mono signed 16-bit PCM in, words
//! out while they are spoken. Also `POST /api/audio/stt-lease`, which warms a local model.
//!
//! Calls block, so callers run them on a worker thread.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::api::Connection;
use crate::http_proxy::{HttpProxyClient, ProxyError, ProxyRequest};
use crate::tts::{open_audio_socket, profile_query};
use crate::ws_tunnel::{UpstreamWsStream, WsMessage};

const SOCKET: &str = "transcribe-stream";
const LEASE_PATH: &str = "/api/audio/stt-lease";
const LEASE: &str = "desktop:voice-input";
const POLL: Duration = Duration::from_millis(20);
/// Longest wait for the final text once the recording ended.
const FINAL_TIMEOUT: Duration = Duration::from_secs(30);
/// The gateway stops refreshing a preview past this much audio.
const PREVIEW_MAX_SECS: usize = 30;

/// Audio for one utterance.
#[derive(Debug)]
pub enum SttInput {
    Pcm(Vec<i16>),
    End,
}

/// Which gateway setting gates the stream, and whether its words are for display only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SttMode {
    pub conversation: bool,
    pub preview: bool,
}

/// Loads the speech-to-text model ahead of the first transcription. Best effort.
pub fn warm_stt(conn: &Connection, profile: Option<&str>) -> Result<(), ProxyError> {
    let request = ProxyRequest {
        method: "POST".into(),
        path: LEASE_PATH.into(),
        query: profile_query(profile)?,
        content_type: Some("application/json".into()),
        body: json!({ "lease": LEASE, "active": true })
            .to_string()
            .into_bytes(),
        ..Default::default()
    };
    HttpProxyClient::new(conn.clone())?
        .forward(&request)
        .map(|_| ())
}

/// Streams one utterance and returns its final text. `None` means the caller transcribes the
/// recording instead: the stream was a preview, was canceled, or the gateway has no live engine.
pub fn transcribe_stream(
    conn: &Connection,
    profile: Option<&str>,
    mode: SttMode,
    sample_rate: u32,
    audio: &Receiver<SttInput>,
    cancel: &AtomicBool,
    on_partial: impl FnMut(String),
) -> Result<Option<String>, ProxyError> {
    let mut extra = Vec::new();
    if mode.conversation {
        extra.push(("purpose", "conversation"));
    }
    if mode.preview {
        extra.push(("mode", "preview"));
    }
    let socket = open_audio_socket(conn, SOCKET, profile, &extra)?;
    pump(
        &socket,
        mode.preview,
        sample_rate,
        audio,
        cancel,
        on_partial,
    )
}

fn pump(
    socket: &UpstreamWsStream,
    preview: bool,
    sample_rate: u32,
    audio: &Receiver<SttInput>,
    cancel: &AtomicBool,
    mut on_partial: impl FnMut(String),
) -> Result<Option<String>, ProxyError> {
    const CLOSED: ProxyError = ProxyError::Transport("live transcription closed early");
    let send = |m: WsMessage| socket.outbound.send(m).map_err(|_| CLOSED);
    let hang_up = || {
        let _ = socket.outbound.send(WsMessage::Close(None));
    };
    send(WsMessage::Text(
        json!({ "sample_rate": sample_rate }).to_string(),
    ))?;
    let mut room = if preview {
        PREVIEW_MAX_SECS * sample_rate as usize
    } else {
        usize::MAX
    };
    let mut ended: Option<Instant> = None;
    loop {
        while ended.is_none() {
            match audio.try_recv() {
                Ok(SttInput::Pcm(samples)) if room > 0 => {
                    room = room.saturating_sub(samples.len());
                    let bytes = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
                    send(WsMessage::Binary(bytes))?;
                }
                Ok(SttInput::Pcm(_)) => {}
                Ok(SttInput::End) if !preview => {
                    send(WsMessage::Text(json!({ "eos": true }).to_string()))?;
                    ended = Some(Instant::now());
                }
                Ok(SttInput::End) | Err(TryRecvError::Disconnected) => {
                    hang_up();
                    return Ok(None);
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        if cancel.load(Ordering::Acquire) {
            hang_up();
            return Ok(None);
        }
        if ended.is_some_and(|at| at.elapsed() > FINAL_TIMEOUT) {
            return Err(ProxyError::Transport("live transcription timed out"));
        }
        let message = match socket.inbound.recv_timeout(POLL) {
            Ok(message) => message?,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(CLOSED),
        };
        match message {
            WsMessage::Text(raw) => {
                let frame: Value = serde_json::from_str(&raw)
                    .map_err(|_| ProxyError::InvalidResponse("invalid transcription frame"))?;
                let text = |key: &str| frame[key].as_str().unwrap_or_default().trim().to_owned();
                match frame["type"].as_str() {
                    Some("partial") => on_partial(text("text")),
                    Some("final") => return Ok(Some(text("transcript"))),
                    Some("error") => return Ok(None),
                    _ => {}
                }
            }
            WsMessage::Close(_) => return Err(CLOSED),
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "stt_stream_tests.rs"]
mod tests;
