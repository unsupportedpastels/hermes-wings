//! Voice readiness (`GET /api/config`) and batch transcription (`POST /api/audio/transcribe`).
//! Never calls `/api/audio/voice-config`; redirects are disabled and responses are bounded.

use crate::api::Connection;
use crate::credentials::{RefreshError, ensure_fresh_bearer, runtime_headers};
use crate::http_proxy::{is_graphic_token, is_reserved_runtime_header, validate_gateway_base};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE, HeaderName, HeaderValue};
use reqwest::{Client, redirect::Policy};
use serde::Deserialize;
use serde_json::{Value, json};
use std::borrow::Borrow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::{fmt, sync};
use tokio::runtime::{Builder, Handle};
use url::Url;

/// Maximum decoded audio payload accepted by `POST /api/audio/transcribe` (25 MiB).
pub const MAX_AUDIO_DECODED_BYTES: usize = 25 * 1024 * 1024;
pub(crate) const MAX_RESP: usize = 256 * 1024;
const CANCEL_POLL: Duration = Duration::from_millis(50);
const CANCELED: VoiceError = VoiceError::Transport("canceled");
pub(crate) type Res<T> = Result<T, VoiceError>;

fn check_active(cancel: &AtomicBool) -> Res<()> {
    if cancel.load(Ordering::Acquire) {
        Err(CANCELED)
    } else {
        Ok(())
    }
}

/// Parsed `200 OK` JSON response from `POST /api/audio/transcribe`.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct TranscribeResult {
    pub ok: bool,
    #[serde(default)]
    pub transcript: String,
    pub provider: Option<String>,
}

impl fmt::Debug for TranscribeResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TranscribeResult")
            .field("ok", &self.ok)
            .field("transcript_len", &self.transcript.len())
            .field("provider", &self.provider)
            .finish()
    }
}

/// Redacted voice client error (never embeds tokens, auth headers, or raw URLs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceError {
    InvalidAudio(&'static str),
    InvalidProfile(&'static str),
    InvalidUrl(&'static str),
    Unauthorized(u16),
    PayloadTooLarge,
    RedirectBlocked(u16),
    HttpStatus(u16),
    ResponseTooLarge,
    InvalidResponse(&'static str),
    Transport(&'static str),
}

impl fmt::Display for VoiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use VoiceError as E;
        match self {
            E::InvalidAudio(m) | E::InvalidProfile(m) | E::InvalidUrl(m) => f.write_str(m),
            E::InvalidResponse(m) | E::Transport(m) => f.write_str(m),
            E::Unauthorized(c) => write!(f, "voice credentials rejected ({c})"),
            E::PayloadTooLarge => f.write_str("audio payload too large"),
            E::RedirectBlocked(c) => write!(f, "redirect blocked ({c})"),
            E::HttpStatus(429) => f.write_str("voice request rate-limited (429)"),
            E::HttpStatus(c) => write!(f, "gateway status ({c})"),
            E::ResponseTooLarge => f.write_str("voice response too large"),
        }
    }
}

impl std::error::Error for VoiceError {}

/// Computes the transcribe timeout (`180 s..=600 s`) from `data_url_len`.
pub fn transcribe_timeout(data_url_len: usize) -> Duration {
    Duration::from_millis((data_url_len as u64).div_ceil(10).clamp(180_000, 600_000))
}

pub(crate) fn validate_profile(raw: Option<&str>) -> Res<Option<&str>> {
    let Some(raw) = raw else { return Ok(None) };
    let bad = |c: char| c.is_control() || matches!(c, '/' | '\\' | '?' | '#' | '&');
    let err = VoiceError::InvalidProfile("bad profile");
    if raw.len() > 256 || raw.bytes().any(|b| b < 0x20 || b == 0x7f) || raw.chars().any(bad) {
        return Err(err);
    }
    match raw.trim() {
        "" => Ok(None),
        t if t.contains("..") => Err(err),
        t => Ok(Some(t)),
    }
}

pub(crate) fn build_url(c: &Connection, path: &str, prof: Option<&str>) -> Res<(Url, bool)> {
    let (base, lo) =
        validate_gateway_base(c).map_err(|_| VoiceError::InvalidUrl("invalid gateway URL"))?;
    let mut u = base.clone();
    u.set_path(&format!("{}{path}", base.path().trim_end_matches('/')));
    if let Some(p) = prof {
        u.query_pairs_mut().append_pair("profile", p);
    }
    let same = u.origin() == base.origin() && u.username().is_empty() && u.password().is_none();
    if same {
        Ok((u, lo))
    } else {
        Err(VoiceError::InvalidUrl("origin escape"))
    }
}

fn parse_stt_enabled(root: &Value) -> Res<bool> {
    const ON: &[&str] = &["1", "on", "true", "yes"];
    let bad = VoiceError::InvalidResponse("invalid config JSON");
    let stt = match root.as_object().ok_or(bad)?.get("stt") {
        None | Some(Value::Null) => return Ok(true),
        Some(Value::Object(m)) => m,
        Some(_) => return Err(bad),
    };
    match stt.get("enabled") {
        None | Some(Value::Null) => Ok(true),
        Some(Value::Bool(b)) => Ok(*b),
        Some(Value::String(s)) => Ok(ON.iter().any(|k| s.trim().eq_ignore_ascii_case(k))),
        Some(Value::Number(n)) => Ok(n.as_f64().is_some_and(|v| v != 0.0 && !v.is_nan())),
        Some(_) => Err(bad),
    }
}

fn make_auth(name: &'static str, raw: &str) -> Res<(&'static str, HeaderValue)> {
    let mut val = HeaderValue::from_str(raw).map_err(|_| VoiceError::Transport("invalid auth"))?;
    val.set_sensitive(true);
    Ok((name, val))
}

async fn call_async(
    conn: Connection,
    lo: bool,
    u: Url,
    t: Duration,
    (body, limit): (Option<Vec<u8>>, usize),
    cancel: impl Borrow<AtomicBool>,
) -> Res<Vec<u8>> {
    use VoiceError as E;
    let (stop, to) = (cancel.borrow(), E::Transport("timeout"));
    tokio::time::timeout(t, async move {
        check_active(stop)?;
        let b = crate::http_proxy::pin_localhost_loopback(Client::builder())
            .user_agent(crate::http_proxy::WINGS_USER_AGENT)
            .no_gzip()
            .redirect(Policy::none());
        let b = (if lo { b.no_proxy() } else { b }).connect_timeout(Duration::from_secs(10));
        let client = b.build().map_err(|_| E::Transport("io"))?;
        let extra = runtime_headers(&conn.url);
        let (bearer, auth) = if conn.token.is_empty() {
            let verb = if body.is_some() { "POST" } else { "GET" };
            let signed = crate::gateway_auth::http_auth(&conn, verb, &u, None).await;
            let signed = signed.transpose().map_err(E::Transport)?;
            let hdr = signed.map(|(name, value)| make_auth(name, &value));
            (None, hdr.transpose()?)
        } else if conn.oauth {
            let tok = match ensure_fresh_bearer(&conn.url, &conn.token, false).await {
                Ok(Some(fresh)) => fresh,
                Ok(None) | Err(RefreshError::Transport(_)) => conn.token.clone(),
                Err(RefreshError::AuthRejected) => return Err(E::Unauthorized(401)),
            };
            if !is_graphic_token(&tok) {
                return Err(E::Transport("invalid auth"));
            }
            let hdr = make_auth("authorization", &format!("Bearer {tok}"))?;
            (Some(tok), Some(hdr))
        } else {
            (
                None,
                Some(make_auth("x-hermes-session-token", &conn.token)?),
            )
        };
        check_active(stop)?;
        let build = |payload: Option<Vec<u8>>, hdr: Option<(&'static str, HeaderValue)>| {
            let has_body = payload.is_some();
            let mut req = match payload {
                Some(b) => {
                    let len = b.len();
                    client
                        .post(u.clone())
                        .header(CONTENT_TYPE, "application/json")
                        .header(CONTENT_LENGTH, len)
                        .body(b)
                }
                None => client.get(u.clone()),
            };
            for (k, v) in &extra {
                if is_reserved_runtime_header(k)
                    || (has_body && k.eq_ignore_ascii_case("content-type"))
                {
                    continue;
                }
                if let (Ok(n), Ok(mut val)) = (k.parse::<HeaderName>(), HeaderValue::from_str(v)) {
                    val.set_sensitive(true);
                    req = req.header(n, val);
                }
            }
            if let Some((n, v)) = hdr {
                req = req.header(n, v);
            }
            req.timeout(t)
        };
        let mut retry_body = if bearer.is_some() { body.clone() } else { None };
        let io = |e: reqwest::Error, m| if e.is_timeout() { to } else { E::Transport(m) };
        let mut resp = build(body, auth).send().await.map_err(|e| io(e, "io"))?;
        if resp.status().as_u16() == 401
            && let Some(cur) = bearer.as_deref()
        {
            check_active(stop)?;
            if let Ok(Some(rot)) = ensure_fresh_bearer(&conn.url, cur, true).await
                && is_graphic_token(&rot)
                && rot != cur
            {
                check_active(stop)?;
                let hdr = make_auth("authorization", &format!("Bearer {rot}"))?;
                resp = build(retry_body.take(), Some(hdr))
                    .send()
                    .await
                    .map_err(|e| io(e, "io"))?;
            }
        }
        drop(retry_body);
        check_active(stop)?;
        match resp.status().as_u16() {
            200 => {}
            c @ (300..=303 | 305..=399) => return Err(E::RedirectBlocked(c)),
            c @ (401 | 403) => return Err(E::Unauthorized(c)),
            413 => return Err(E::PayloadTooLarge),
            c => return Err(E::HttpStatus(c)),
        }
        if resp.content_length().is_some_and(|n| n > limit as u64) {
            return Err(E::ResponseTooLarge);
        }
        let mut out = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| io(e, "read"))? {
            check_active(stop)?;
            if out.len().saturating_add(chunk.len()) > limit {
                return Err(E::ResponseTooLarge);
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    })
    .await
    .unwrap_or(Err(to))
}

/// Sends one request on a runtime of its own and returns a reply of at most `limit` bytes.
pub(crate) fn call(
    c: &Connection,
    lo: bool,
    u: Url,
    t: Duration,
    body: (Option<Vec<u8>>, usize),
    cancel: &AtomicBool,
) -> Res<Vec<u8>> {
    use VoiceError as E;
    check_active(cancel)?;
    if !c.token.is_empty() && !is_graphic_token(&c.token) {
        return Err(E::Transport("invalid auth"));
    }
    let (conn, to) = (c.clone(), E::Transport("timeout"));
    if Handle::try_current().is_ok() {
        let mut b = Builder::new_multi_thread();
        b.worker_threads(1).thread_name("wings-voice").enable_all();
        let rt = b.build().map_err(|_| E::Transport("runtime init"))?;
        let stop = sync::Arc::new(AtomicBool::new(false));
        let fut = call_async(conn, lo, u, t, body, sync::Arc::clone(&stop));
        let (tx, rx) = sync::mpsc::sync_channel(1);
        let task = rt.spawn(async move { _ = tx.send(fut.await) });
        let (start, wait) = (Instant::now(), t.saturating_add(Duration::from_secs(2)));
        let res = loop {
            if cancel.load(Ordering::Acquire) {
                stop.store(true, Ordering::Release);
                task.abort();
                break Err(CANCELED);
            }
            let rem = wait.saturating_sub(start.elapsed());
            if rem.is_zero() {
                stop.store(true, Ordering::Release);
                task.abort();
                break Err(to);
            }
            match rx.recv_timeout(rem.min(CANCEL_POLL)) {
                Ok(res) => break res,
                Err(sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(sync::mpsc::RecvTimeoutError::Disconnected) => {
                    break Err(E::Transport("runtime exited"));
                }
            }
        };
        // Abort detached hyper connection tasks (and queued write buffers / socket FDs)
        // immediately rather than letting them flush on a shared runtime after cancel/timeout.
        rt.shutdown_background();
        return res;
    }
    let rt = Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| E::Transport("runtime init"))?;
    let fut = call_async(conn, lo, u, t, body, cancel);
    let res = rt.block_on(async {
        let watch = async {
            let mut tick = tokio::time::interval(CANCEL_POLL);
            loop {
                tick.tick().await;
                if cancel.load(Ordering::Acquire) {
                    return;
                }
            }
        };
        tokio::select! {
            biased;
            () = watch => Err(CANCELED),
            res = fut => res,
        }
    });
    // Drop the isolated runtime immediately so detached hyper connection tasks and any queued
    // large upload buffer are torn down without flushing to a stalled or slow peer.
    rt.shutdown_background();
    res
}

/// Checks `GET /api/config` (`stt.enabled`) with a 3 s timeout. Missing or `null` `stt` /
/// `stt.enabled` defaults to `Ok(true)` (`519585b:apps/desktop/src/lib/stt-gate.ts:12-26`);
/// HTTP errors, timeouts, redirects, and malformed non-object payloads fail closed (`Err(...)`).
pub fn check_voice_ready(conn: &Connection) -> Res<bool> {
    check_voice_ready_for_profile(conn, None)
}

/// Checks `GET /api/config` (`stt.enabled`) scoped to `profile` when non-blank, with a 3 s
/// timeout.
pub fn check_voice_ready_for_profile(conn: &Connection, profile: Option<&str>) -> Res<bool> {
    check_voice_ready_for_profile_with_cancel(conn, profile, &AtomicBool::new(false))
}

/// Like [`check_voice_ready_for_profile`], aborting with `VoiceError::Transport("canceled")`
/// when `cancel` becomes `true`.
pub fn check_voice_ready_for_profile_with_cancel(
    conn: &Connection,
    profile: Option<&str>,
    cancel: &AtomicBool,
) -> Res<bool> {
    check_voice_ready_in(conn, profile, Duration::from_secs(3), cancel)
}

fn check_voice_ready_in(
    conn: &Connection,
    profile: Option<&str>,
    t: Duration,
    cancel: &AtomicBool,
) -> Res<bool> {
    check_active(cancel)?;
    let (u, lo) = build_url(conn, "/api/config", validate_profile(profile)?)?;
    let b = call(conn, lo, u, t, (None, MAX_RESP), cancel)?;
    let bad = VoiceError::InvalidResponse("invalid config JSON");
    parse_stt_enabled(&serde_json::from_slice(&b).map_err(|_| bad)?)
}

/// Uploads `wav_bytes` as a base64 WAV data URL to `POST /api/audio/transcribe`.
pub fn transcribe_wav(
    conn: &Connection,
    wav_bytes: &[u8],
    profile: Option<&str>,
) -> Res<TranscribeResult> {
    transcribe_wav_with_cancel(conn, wav_bytes, profile, &AtomicBool::new(false))
}

/// Like [`transcribe_wav`], checking `cancel` before encoding, before dialing, during upload,
/// and while awaiting or reading the response, returning `VoiceError::Transport("canceled")`
/// when aborted.
pub fn transcribe_wav_with_cancel(
    conn: &Connection,
    wav_bytes: &[u8],
    profile: Option<&str>,
    cancel: &AtomicBool,
) -> Res<TranscribeResult> {
    check_active(cancel)?;
    if wav_bytes.is_empty() || wav_bytes.len() > MAX_AUDIO_DECODED_BYTES {
        return Err(VoiceError::InvalidAudio("audio must be 1..=25 MiB"));
    }
    let (u, lo) = build_url(conn, "/api/audio/transcribe", validate_profile(profile)?)?;
    if !conn.token.is_empty() && !is_graphic_token(&conn.token) {
        return Err(VoiceError::Transport("invalid auth"));
    }
    let mut data = "data:audio/wav;base64,".to_owned();
    STANDARD.encode_string(wav_bytes, &mut data);
    let t = transcribe_timeout(data.len());
    check_active(cancel)?;
    let body = serde_json::to_vec(&json!({ "data_url": data, "mime_type": "audio/wav" }))
        .map_err(|_| VoiceError::Transport("encode failed"))?;
    drop(data);
    let b = call(conn, lo, u, t, (Some(body), MAX_RESP), cancel)?;
    serde_json::from_slice(&b).map_err(|_| VoiceError::InvalidResponse("invalid JSON"))
}

#[cfg(test)]
mod tests {
    use super::{VoiceError as E, *};
    use crate::credentials::deny_os_keychain;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    type Seen = Arc<sync::Mutex<(String, String)>>;

    fn mock(st: &str, hd: &str, body: Vec<u8>) -> (Connection, Seen) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let c = Connection {
            url: format!("http://{}", l.local_addr().unwrap()),
            token: "tok-sec-99".into(),
            ..Default::default()
        };
        let seen: Seen = Default::default();
        let out = Arc::clone(&seen);
        let resp = format!("HTTP/1.1 {st}\r\n{hd}Connection: close\r\n\r\n");
        std::thread::spawn(move || {
            let Ok((mut s, _)) = l.accept() else { return };
            let mut r = BufReader::new(s.try_clone().unwrap());
            let (mut req, mut ln, mut cl) = (String::new(), String::new(), 0usize);
            while r.read_line(&mut ln).unwrap_or(0) > 2 {
                let raw = ln.as_bytes();
                if raw.len() > 15 && raw[..15].eq_ignore_ascii_case(b"content-length:") {
                    cl = ln[15..].trim().parse().unwrap_or(0);
                }
                req.push_str(&ln);
                ln.clear();
            }
            let mut bin = vec![0u8; cl];
            let _ = r.read_exact(&mut bin);
            *out.lock().unwrap() = (req, String::from_utf8_lossy(&bin).into());
            let _ = s.write_all(resp.as_bytes());
            let _ = s.write_all(&body);
        });
        (c, seen)
    }

    #[test]
    fn timeout_and_input_validation() {
        deny_os_keychain();
        let ms = |n| transcribe_timeout(n).as_millis();
        assert_eq!([ms(0), ms(1_800_000)], [180_000, 180_000]);
        assert_eq!([ms(1_800_001), ms(9_999_999)], [180_001, 600_000]);
        let c = Connection {
            url: "http://127.0.0.1:9".into(),
            ..Default::default()
        };
        let bad_wav = Err(E::InvalidAudio("audio must be 1..=25 MiB"));
        assert_eq!(transcribe_wav(&c, &[], None), bad_wav);
        let big = vec![0; MAX_AUDIO_DECODED_BYTES + 1];
        assert_eq!(transcribe_wav(&c, &big, None), bad_wav);
        let bad_p = Err(E::InvalidProfile("bad profile"));
        assert_eq!(transcribe_wav(&c, b"RIFF", Some("../x")), bad_p);
    }

    #[test]
    fn check_voice_ready_states() {
        deny_os_keychain();
        let (c, seen) = mock("200 OK", "", br#"{"stt":{"enabled":true}}"#.to_vec());
        assert_eq!(check_voice_ready(&c), Ok(true));
        let h = seen.lock().unwrap().0.clone();
        assert!(h.starts_with("GET /api/config HTTP/1.1\r\n"));
        let bad = Err(E::InvalidResponse("invalid config JSON"));
        for (st, b, want) in [
            ("200 OK", "{}", Ok(true)),
            ("200 OK", r#"{"stt":{"enabled":"yes"}}"#, Ok(true)),
            ("200 OK", r#"{"stt":{"enabled":false}}"#, Ok(false)),
            ("200 OK", r#"{"stt":{"enabled":"no"}}"#, Ok(false)),
            ("500 ERR", "{}", Err(E::HttpStatus(500))),
            ("200 OK", "[]", bad),
        ] {
            assert_eq!(check_voice_ready(&mock(st, "", b.into()).0), want);
        }
    }

    #[test]
    fn transcribe_round_trip_and_guards() {
        deny_os_keychain();
        let ok = br#"{"ok":true,"transcript":"hi","provider":"openai"}"#.to_vec();
        let (c, seen) = mock("200 OK", "", ok);
        let r = transcribe_wav(&c, b"RIFF", Some("work")).unwrap();
        assert_eq!((r.ok, &r.transcript[..]), (true, "hi"));
        assert_eq!(r.provider.as_deref(), Some("openai"));
        let (h, b) = seen.lock().unwrap().clone();
        let hl = h.to_ascii_lowercase();
        assert!(h.starts_with("POST /api/audio/transcribe?profile=work HTTP/1.1\r\n"));
        assert!(hl.contains("x-hermes-session-token: tok-sec-99\r\n"));
        assert!(!hl.contains("\r\norigin:"));
        let v: Value = serde_json::from_str(&b).unwrap();
        assert_eq!(v["data_url"], "data:audio/wav;base64,UklGRg==");
        let (c2, s2) = mock("200 OK", "", br#"{"ok":true,"transcript":""}"#.to_vec());
        let r2 = transcribe_wav(&c2, b"RIFF", Some("  ")).unwrap();
        assert_eq!(r2.provider, None);
        let h2 = s2.lock().unwrap().0.clone();
        assert!(h2.starts_with("POST /api/audio/transcribe HTTP"));
        let loc = "Location: http://127.0.0.1:9/x\r\n";
        for (st, hd, body, want) in [
            ("401 NO", "", vec![], E::Unauthorized(401)),
            ("403 NO", "", vec![], E::Unauthorized(403)),
            ("413 BIG", "", vec![], E::PayloadTooLarge),
            ("302 GO", loc, vec![], E::RedirectBlocked(302)),
            ("304 NM", "", vec![], E::HttpStatus(304)),
            ("200 OK", "", vec![b'x'; MAX_RESP + 1], E::ResponseTooLarge),
        ] {
            let err = transcribe_wav(&mock(st, hd, body).0, b"RIFF", None).unwrap_err();
            assert_eq!(err, want);
            assert!(!err.to_string().contains("tok-sec-99"));
        }
    }

    #[test]
    fn check_voice_ready_timeout() {
        deny_os_keychain();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let (mut c, (_tx, rx)) = (Connection::default(), sync::mpsc::channel::<()>());
        c.url = format!("http://{}", l.local_addr().unwrap());
        std::thread::spawn(move || _ = (l.accept(), l.accept(), rx.recv()));
        let (t, want, no) = (
            Duration::from_millis(30),
            Err(E::Transport("timeout")),
            AtomicBool::new(false),
        );
        assert_eq!(check_voice_ready_in(&c, None, t, &no), want);
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        assert_eq!(
            rt.block_on(async { check_voice_ready_in(&c, None, t, &no) }),
            want
        );
    }

    #[test]
    fn voice_supports_oauth_bearer_subpath_content_length_and_profile_ready() {
        deny_os_keychain();
        let ok = br#"{"ok":true,"transcript":"hello world","provider":"whisper"}"#.to_vec();
        let (mut c, seen) = mock("200 OK", "", ok);
        c.url.push_str("/hermes/");
        c.oauth = true;
        c.token = "oauth-sample-tok".into();

        let res = transcribe_wav(&c, b"RIFF1234", Some("research")).unwrap();
        assert_eq!(res.transcript, "hello world");
        assert!(res.ok);
        assert_eq!(res.provider.as_deref(), Some("whisper"));

        let (head, body) = seen.lock().unwrap().clone();
        assert!(
            head.starts_with("POST /hermes/api/audio/transcribe?profile=research HTTP/1.1\r\n"),
            "unexpected head: {head}"
        );
        let lower = head.to_ascii_lowercase();
        let expected_auth = format!("{}: {} oauth-sample-tok\r\n", "authorization", "bearer");
        assert!(lower.contains(&expected_auth), "missing bearer: {head}");
        assert!(!lower.contains("x-hermes-session-token:"));
        assert!(lower.contains("content-type: application/json\r\n"));
        let cl_lines: Vec<&str> = lower
            .lines()
            .filter(|line| line.starts_with("content-length:"))
            .collect();
        assert_eq!(cl_lines, vec![format!("content-length: {}", body.len())]);
        let payload: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(payload["mime_type"], "audio/wav");
        assert_eq!(payload["data_url"], "data:audio/wav;base64,UklGRjEyMzQ=");

        let (mut cfg_conn, cfg_seen) = mock("200 OK", "", br#"{"stt":{"enabled":false}}"#.to_vec());
        cfg_conn.url.push_str("/hermes/api/ws");
        cfg_conn.oauth = true;
        cfg_conn.token = "oauth-sample-tok".into();
        assert_eq!(
            check_voice_ready_for_profile(&cfg_conn, Some("research")),
            Ok(false)
        );
        let cfg_head = cfg_seen.lock().unwrap().0.clone();
        assert!(
            cfg_head.starts_with("GET /hermes/api/config?profile=research HTTP/1.1\r\n"),
            "unexpected head: {cfg_head}"
        );
        assert!(cfg_head.to_ascii_lowercase().contains(&expected_auth));
        assert_eq!(
            check_voice_ready_for_profile(&cfg_conn, Some("../bad")),
            Err(E::InvalidProfile("bad profile"))
        );
    }

    #[test]
    fn voice_filters_runtime_headers_formats_429_and_retries_401_refresh() {
        use crate::credentials::{
            NativeTokenSet, StoredRecord, clear_runtime_record, sync_runtime_record,
        };
        deny_os_keychain();
        let err_429 = E::HttpStatus(429).to_string();
        assert!(err_429.contains("rate-limited") && err_429.contains("429"));
        let err_500 = E::HttpStatus(500).to_string();
        assert!(err_500.contains("500"));

        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        sync_runtime_record(
            &base,
            &StoredRecord {
                oauth: Some(NativeTokenSet {
                    access_token: "old-voice-tok".into(),
                    refresh_token: "voice-rt-1".into(),
                    expires_at: 2_500_000_000,
                    provider: "nous".into(),
                    user_id: "u1".into(),
                    ..Default::default()
                }),
                headers: vec![
                    ("Host".into(), "evil.example.test".into()),
                    ("Origin".into(), "https://evil.example.test".into()),
                    ("Content-Length".into(), "999".into()),
                    ("Content-Type".into(), "text/plain".into()),
                    ("Transfer-Encoding".into(), "chunked".into()),
                    ("Authorization".into(), "Bearer spoofed".into()),
                    ("X-Hermes-Session-Token".into(), "stale-voice-sess".into()),
                    ("Connection".into(), "upgrade".into()),
                    ("Upgrade".into(), "h2c".into()),
                    ("Proxy-Connection".into(), "keep-alive".into()),
                    ("Proxy-Authorization".into(), "Basic cHJveHk=".into()),
                    ("Sec-Fetch-Site".into(), "cross-site".into()),
                    ("X-Hermes-Profile".into(), "spoof-prof".into()),
                    ("X-Hermes-Connection-Id".into(), "spoof-cid".into()),
                    ("X-Hermes-Gateway-Ticket".into(), "spoof-ticket".into()),
                    ("X-Custom-Proxy".into(), "keep-me".into()),
                ],
                ..Default::default()
            },
        );
        let srv = std::thread::spawn(move || {
            let mut reqs = Vec::new();
            for (st, body) in [
                ("401 Unauthorized", "{}"),
                (
                    "200 OK",
                    r#"{"access_token":"new-voice-tok","refresh_token":"voice-rt-2","expires_at":2500000000}"#,
                ),
                ("200 OK", r#"{"ok":true,"transcript":"done"}"#),
            ] {
                let (mut s, _) = l.accept().unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let (mut h, mut ln, mut cl) = (String::new(), String::new(), 0usize);
                while r.read_line(&mut ln).unwrap_or(0) > 2 {
                    if ln.to_ascii_lowercase().starts_with("content-length:") {
                        cl = ln[15..].trim().parse().unwrap_or(0);
                    }
                    h.push_str(&ln);
                    ln.clear();
                }
                let mut buf = vec![0u8; cl];
                let _ = r.read_exact(&mut buf);
                reqs.push(h);
                let reply = format!(
                    "HTTP/1.1 {st}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(reply.as_bytes());
            }
            reqs
        });
        let conn = Connection {
            url: base.clone(),
            token: "old-voice-tok".into(),
            oauth: true,
            profile: "default".into(),
        };
        let res = transcribe_wav(&conn, b"RIFF", None).unwrap();
        let reqs = srv.join().unwrap();
        clear_runtime_record(&base);
        assert_eq!(res.transcript, "done");
        let first = reqs[0].to_ascii_lowercase();
        assert!(!first.contains("evil.example.test"));
        assert!(!first.contains("content-type: text/plain"));
        assert!(!first.contains("transfer-encoding:"));
        assert!(!first.contains("spoofed"));
        assert!(!first.contains("stale-voice-sess"));
        assert!(!first.contains("x-hermes-session-token:"));
        assert!(!first.contains("upgrade:"));
        assert!(!first.contains("h2c"));
        assert!(!first.contains("proxy-connection:"));
        assert!(!first.contains("proxy-authorization:"));
        assert!(!first.contains("sec-fetch-site:"));
        assert!(!first.contains("x-hermes-profile:"));
        assert!(!first.contains("x-hermes-connection-id:"));
        assert!(!first.contains("x-hermes-gateway-ticket:"));
        assert!(!first.contains("spoof-ticket"));
        assert!(first.contains("x-custom-proxy: keep-me\r\n"));
        let auth_first: Vec<&str> = first
            .lines()
            .filter(|l| l.starts_with("authorization:"))
            .collect();
        assert_eq!(auth_first.len(), 1);
        assert!(reqs[1].starts_with("POST /auth/native/refresh "));
        let retry = reqs[2].to_ascii_lowercase();
        let want_retry = format!("{}: {} new-voice-tok\r\n", "authorization", "bearer");
        assert!(retry.contains(&want_retry));
    }

    #[test]
    fn voice_rejects_bad_urls_non_graphic_tokens_and_redacts_transcript_debug() {
        deny_os_keychain();
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        silent.set_nonblocking(true).unwrap();
        let base = format!("http://{}", silent.local_addr().unwrap());

        for bad_url in [
            "http://127.0.0.1:8642\\evil",
            "https://host.invalid\r\n/api",
            "https://host.invalid/a\x01b",
            "https://host.invalid/a\x7fb",
        ] {
            let c = Connection {
                url: bad_url.into(),
                ..Default::default()
            };
            assert!(
                matches!(check_voice_ready(&c), Err(E::InvalidUrl(_))),
                "accepted {bad_url:?}"
            );
            assert!(
                matches!(transcribe_wav(&c, b"RIFF", None), Err(E::InvalidUrl(_))),
                "accepted {bad_url:?}"
            );
        }

        for oauth in [false, true] {
            for bad_tok in [
                "   ",
                "tok bad",
                "tok\tbad",
                "tok\r\n",
                "tok\x7f",
                "tok\u{00e9}",
            ] {
                let c = Connection {
                    url: base.clone(),
                    token: bad_tok.into(),
                    oauth,
                    ..Default::default()
                };
                assert_eq!(check_voice_ready(&c), Err(E::Transport("invalid auth")));
                assert_eq!(
                    transcribe_wav(&c, b"RIFF", None),
                    Err(E::Transport("invalid auth"))
                );
            }
        }
        assert!(matches!(
            silent.accept(),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
        ));

        let res = TranscribeResult {
            ok: true,
            transcript: "private-spoken-phrase".into(),
            provider: Some("whisper".into()),
        };
        let dbg = format!("{res:?}");
        assert!(!dbg.contains("private-spoken-phrase"));
        assert!(dbg.contains("transcript_len: 21"));
    }
}

#[cfg(test)]
#[path = "voice_tests.rs"]
mod cancel_tests;
