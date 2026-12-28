//! Extended authenticated `/api/*` REST helpers outside `live_rest.rs`.
//! Excludes `/api/fs/read-data-url`, `/api/fs/read-text`, `/api/audio/tts-lease`, and
//! `/api/audio/speak-stream`. All HTTP routes through [`HttpProxyClient`] (R2), caps request and
//! response sizes, RFC 3986-encodes queries, and pins an immutable [`RestTarget`] snapshot before
//! spawning background work (no TOCTOU / cross-gateway drift). Inherited `HttpProxyClient` bounds:
//! 4 MiB non-transfer request body cap, fixed 30 s timeout, and no `HEAD` method.
use crate::live_client::media_fetch as mf;
use crate::live_rest::{percent_encode, shared_runtime};
use crate::runtime::sanitize_error_message;
use crate::status_card::worktree::refusal;
use crate::upstream::SharedHttpProxy;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::norm_profile;
use serde_json::{Map, Value, json};
use std::collections::{HashSet, hash_map::RandomState};
use std::fmt::{self, Write as _};
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use wings_protocol::http_proxy::{
    FILE_UPLOAD_PATH, HttpProxyClient, MAX_DOWNLOAD_BODY_BYTES, MAX_PROXY_BODY_BYTES,
    MAX_TEXT_BODY_BYTES, MAX_TEXT_SAVE_BYTES, MAX_UPLOAD_FILE_BYTES, ProxyError as Pe,
    ProxyRequest, ProxyResponse, READ_TEXT_PATH, max_request_body_bytes,
};
pub(crate) const MAX_TICKET_JSON_BYTES: usize = 64 * 1024;
pub(crate) const MAX_SMALL_JSON_BYTES: usize = 256 * 1024;
pub(crate) const MAX_STANDARD_JSON_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_LARGE_JSON_BYTES: usize = MAX_PROXY_BODY_BYTES;
pub(crate) const MAX_MEDIA_PROXY_BODY_BYTES: usize = mf::MAX_READ_DATA_URL_BODY_BYTES;
pub(crate) const MAX_PR_SCAN_IDS: usize = 2_000;
const CAP_T: usize = MAX_TICKET_JSON_BYTES;
const CAP_S: usize = MAX_SMALL_JSON_BYTES;
const CAP_M: usize = MAX_STANDARD_JSON_BYTES;
const CAP_L: usize = MAX_LARGE_JSON_BYTES;
static MULTIPART_SEQ: AtomicU64 = AtomicU64::new(1);
type OptS<'a> = Option<&'a str>;
type Res<T> = Result<T, RestError>;
type Rt = RestTarget;
type Re = RestError;
type Hpc = HttpProxyClient;
type Sh = SharedHttpProxy;

/// Structured, secret-redacted error returned by extended `/api/*` REST helpers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RestError {
    InvalidInput(String),
    HttpStatus { status: u16, detail: Option<String> },
    InvalidResponse(String),
    Transport(String),
}
impl RestError {
    pub(crate) fn status(&self) -> Option<u16> {
        match self {
            Self::HttpStatus { status, .. } => Some(*status),
            _ => None,
        }
    }
    pub(crate) fn is_missing_route(&self) -> bool {
        matches!(self.status(), Some(404 | 405))
    }
}
impl fmt::Display for RestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(m) | Self::InvalidResponse(m) | Self::Transport(m) => f.write_str(m),
            Self::HttpStatus {
                status,
                detail: Some(d),
            } => write!(f, "HTTP {status}: {d}"),
            Self::HttpStatus {
                status,
                detail: None,
            } => write!(f, "HTTP {status}"),
        }
    }
}
impl std::error::Error for RestError {}

/// Immutable gateway/profile snapshot captured before spawning background REST work.
/// Reuse the acquiring snapshot for paired releases (`stt-lease`, `voice-live/release`).
#[derive(Clone, Debug)]
pub(crate) struct RestTarget {
    pub(crate) client: HttpProxyClient,
    pub(crate) profile: Option<String>,
    pub(crate) connection_id: Option<String>,
    pub(crate) connection_generation: u64,
    captured_profile: String,
    captured_active: Option<String>,
}
impl RestTarget {
    pub(crate) fn for_client(client: Hpc) -> Self {
        Self::new(client, None, None, 0).expect("empty scope")
    }
    pub(crate) fn new(client: Hpc, p: OptS<'_>, c: OptS<'_>, g: u64) -> Res<Self> {
        let (profile, connection_id) = (scope(p, 256, "profile")?, scope(c, 128, "connection ID")?);
        let captured_profile = norm_profile(&client.connection().profile).to_owned();
        Ok(Self {
            client,
            profile,
            connection_id,
            connection_generation: g,
            captured_profile,
            captured_active: None,
        })
    }
    /// Snapshots `shared` under one read lock and releases it immediately.
    pub(crate) fn from_shared(s: &Sh, g: u64, p: OptS<'_>, c: OptS<'_>) -> Res<Option<Self>> {
        let cl = s.read().unwrap_or_else(|e| e.into_inner()).clone();
        cl.map(|client| Self::new(client, p, c, g)).transpose()
    }
    /// Captures the connected live gateway. `None` inherits `ws.workspace` fields; `Some("")` clears.
    pub(crate) fn capture(ws: &WingsWorkspace, prof: OptS<'_>, cid: OptS<'_>) -> Res<Option<Self>> {
        if !ws.is_live_mode() || ws.connection_mode != ConnectionMode::Connected {
            return Ok(None);
        }
        let Some(c) = ws.secondary.upstream().http_client() else {
            return Ok(None);
        };
        let p = Some(prof.unwrap_or(&ws.workspace.active_profile));
        let id = Some(cid.unwrap_or(&ws.workspace.connection_id));
        let mut t = Self::new(c, p, id, ws.live.connection_generation)?;
        t.captured_active = Some(norm_profile(&ws.workspace.active_profile).to_owned());
        Ok(Some(t))
    }
    /// Overrides the request profile query/body field without altering the captured client binding.
    pub(crate) fn with_profile(&self, prof: OptS<'_>) -> Res<Self> {
        Ok(Self {
            profile: scope(prof, 256, "profile")?,
            ..self.clone()
        })
    }
    fn binding_matches(&self, cur: Option<&Hpc>) -> bool {
        let (u, p) = (&self.client.connection().url, &self.captured_profile);
        cur.is_some_and(|c| c.connection().url == *u && norm_profile(&c.connection().profile) == p)
    }
    pub(crate) fn is_stale_shared(&self, shared: &Sh, cur_gen: u64) -> bool {
        let guard = shared.read().unwrap_or_else(|e| e.into_inner());
        self.connection_generation != cur_gen || !self.binding_matches(guard.as_ref())
    }
    pub(crate) fn is_stale(&self, ws: &WingsWorkspace) -> bool {
        let cur = ws.secondary.upstream().http_client();
        let active = norm_profile(&ws.workspace.active_profile);
        let moved = self.captured_active.as_deref().is_some_and(|p| p != active);
        ws.is_stale_conn(self.connection_generation) || moved || !self.binding_matches(cur.as_ref())
    }
    /// Moves this frozen snapshot onto a named worker thread and executes `f` against it.
    pub(crate) fn spawn_blocking<T: Send + 'static>(
        self,
        name: &str,
        f: impl FnOnce(&Self) -> T + Send + 'static,
    ) -> Res<async_channel::Receiver<T>> {
        let t = name.trim();
        let n = if t.is_empty() || has_ctrl(t) {
            "wings-rest"
        } else {
            t
        };
        let (tx, rx) = async_channel::bounded(1);
        let err = |_| Re::Transport("failed to spawn REST worker thread".into());
        std::thread::Builder::new()
            .name(n.into())
            .spawn(move || {
                let _ = tx.send_blocking(f(&self));
            })
            .map_err(err)?;
        Ok(rx)
    }
    fn pq(&self) -> Option<String> {
        let p = percent_encode(self.profile.as_deref()?);
        Some(format!("profile={p}"))
    }
    fn get(&self, p: &str, q: Option<String>, cap: usize) -> Res<Value> {
        send_json(self, "GET", p, q, None, cap)
    }
    fn post(&self, p: &str, q: Option<String>, b: Option<&Value>, cap: usize) -> Res<Value> {
        send_json(self, "POST", p, q, b, cap)
    }
    fn post_p(&self, p: &str, b: &Value, cap: usize) -> Res<Value> {
        send_json(self, "POST", p, self.pq(), Some(b), cap)
    }
}

macro_rules! def_types {
    ($(enum $en:ident { $($ev:ident => $el:literal),+ };)* $(#[$($da:meta),*] struct $sn:ident $(<$lt:lifetime>)? { $($fn_:ident : $ft:ty),+ };)*) => {
        $(#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub(crate) enum $en { $($ev),+ }
          impl $en { pub(crate) fn as_str(self) -> &'static str { match self { $(Self::$ev => $el),+ } } })*
        $(#[derive($($da),*)] pub(crate) struct $sn $(<$lt>)? { $(pub(crate) $fn_: $ft),+ })*
    };
}
def_types! {
    enum FileTicketRoute { Download => "download", Stream => "stream" };
    enum UpdateChannel { Stable => "stable", Canary => "canary", Main => "main" };
    enum ReportFormat { Md => "md", Docx => "docx", Pdf => "pdf" };
    #[Clone, Debug, PartialEq, Eq] struct BinaryResponse { status: u16, content_type: String, headers: Vec<(String, String)>, body: Vec<u8> };
    #[Clone, Debug, Default] struct VoiceLiveSessionParams<'a> { engine: OptS<'a>, sdp: OptS<'a>, history: Option<&'a [Value]>, model: OptS<'a>, voice: OptS<'a>, resume_handle: OptS<'a>, no_search: bool };
    #[Clone, Copy, Debug, Default] struct UpdateParams<'a> { force: bool, escalate: bool, action_id: OptS<'a> };
    #[Clone, Copy, Debug, Default] struct LogsQuery<'a> { file: OptS<'a>, lines: Option<usize>, level: OptS<'a>, component: OptS<'a>, search: OptS<'a> };
    #[Clone, Copy, Debug, Default] struct SessionSearchQuery<'a> { query: &'a str, limit: Option<usize>, source: OptS<'a>, sources: OptS<'a>, exclude_sources: OptS<'a> };
    #[Clone, Copy, Debug] struct FileFetchParams<'a> { path: &'a str, session_id: OptS<'a>, ticket: OptS<'a>, range: OptS<'a>, max_bytes: usize };
}
impl BinaryResponse {
    pub(crate) fn header(&self, name: &str) -> OptS<'_> {
        let h = self
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name));
        h.map(|(_, v)| v.trim()).filter(|v| !v.is_empty())
    }
}
fn has_ctrl(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7f) || s.chars().any(char::is_control)
}
fn bad(msg: impl Into<String>) -> Re {
    Re::InvalidInput(msg.into())
}
fn opt_s<'a>(raw: OptS<'a>, lbl: &str) -> Res<OptS<'a>> {
    let Some(r) = raw else { return Ok(None) };
    if has_ctrl(r) {
        return Err(bad(format!("{lbl} contains control characters")));
    }
    let t = r.trim();
    Ok((!t.is_empty()).then_some(t))
}
fn req_s<'a>(raw: &'a str, lbl: &str) -> Res<&'a str> {
    opt_s(Some(raw), lbl)?.ok_or_else(|| bad(format!("{lbl} is required")))
}
fn scope(raw: OptS<'_>, max: usize, lbl: &str) -> Res<Option<String>> {
    let err = || bad(format!("invalid {lbl}"));
    if raw.is_some_and(|r| r.len() > max) {
        return Err(err());
    }
    let Some(t) = opt_s(raw, lbl).map_err(|_| err())? else {
        return Ok(None);
    };
    if t.contains("..") || t.contains(['/', '\\']) {
        return Err(err());
    }
    Ok(Some(t.to_owned()))
}
fn put_opt(m: &mut Map<String, Value>, k: &str, raw: OptS<'_>) -> Res<()> {
    if let Some(v) = opt_s(raw, k)? {
        m.insert(k.into(), v.into());
    }
    Ok(())
}
fn check_ticket(raw: &str, resp: bool) -> Res<&str> {
    let t = raw.trim();
    let ch = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
    if !t.is_empty() && t.len() <= 256 && t.bytes().all(ch) {
        return Ok(t);
    }
    if resp {
        Err(Re::InvalidResponse("missing or invalid file ticket".into()))
    } else {
        Err(bad("invalid file ticket"))
    }
}
fn check_entry_name(raw: &str) -> Res<&str> {
    let err = || bad("invalid entry name");
    let t = req_s(raw, "entry name").map_err(|_| err())?;
    (!matches!(t, "." | "..") && !t.contains(['/', '\\']))
        .then_some(t)
        .ok_or_else(err)
}
fn check_http_url(raw: &str) -> Res<&str> {
    let t = raw.trim();
    if t.is_empty() || t.len() > 8_192 || has_ctrl(t) || t.chars().any(char::is_whitespace) {
        return Err(bad("invalid media proxy URL"));
    }
    let http = |s: &str| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https");
    let Some((_, rest)) = t.split_once("://").filter(|(s, _)| http(s)) else {
        return Err(bad("media proxy URL must use http:// or https://"));
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if host.is_empty() || host.contains('@') {
        return Err(bad("invalid media proxy URL host"));
    }
    Ok(t)
}
fn check_range(raw: OptS<'_>) -> Res<OptS<'_>> {
    let Some(r) = opt_s(raw, "Range header")? else {
        return Ok(None);
    };
    let ok = r.len() > 6 && r.len() <= 256 && r.is_ascii() && r[..6].eq_ignore_ascii_case("bytes=");
    ok.then_some(Some(r))
        .ok_or_else(|| bad("invalid Range header"))
}
#[derive(Default)]
struct Query(String);
impl Query {
    fn push(&mut self, k: &str, v: &str) {
        if !self.0.is_empty() {
            self.0.push('&');
        }
        let _ = write!(self.0, "{k}={}", percent_encode(v));
    }
    fn opt(&mut self, k: &str, v: OptS<'_>) -> Res<()> {
        if let Some(s) = opt_s(v, k)? {
            self.push(k, s);
        }
        Ok(())
    }
    fn prof(&mut self, t: &Rt) {
        if let Some(p) = t.profile.as_deref() {
            self.push("profile", p);
        }
    }
    fn done(self) -> Option<String> {
        (!self.0.is_empty()).then_some(self.0)
    }
}
fn fs_path_q(t: &Rt, path: &str, sid: OptS<'_>) -> Res<Option<String>> {
    let mut q = Query::default();
    q.push("path", req_s(path, "path")?);
    q.prof(t);
    q.opt("session_id", sid)?;
    Ok(q.done())
}
fn flag_q(t: &Rt, k: &str, v: &str, on: bool) -> Option<String> {
    let mut q = Query::default();
    if on {
        q.push(k, v);
    }
    q.prof(t);
    q.done()
}
fn trunc_utf8(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
fn http_err(t: &Rt, resp: &ProxyResponse) -> Re {
    let sec = [t.client.connection().token.as_str()];
    let pick = |v: Value| {
        let s = v["detail"]
            .as_str()
            .or_else(|| v["detail"]["message"].as_str());
        let raw = s
            .or_else(|| v["error"].as_str())
            .or_else(|| v["message"].as_str())?
            .trim();
        let clean = (!raw.is_empty()).then(|| sanitize_error_message(raw, &sec))?;
        let b = trunc_utf8(clean.trim(), 256);
        (!b.is_empty()).then(|| b.to_owned())
    };
    let body: Option<Value> = serde_json::from_slice(&resp.body).ok();
    let detail = body.and_then(|v| refusal(&v).or_else(|| pick(v)));
    Re::HttpStatus {
        status: resp.status,
        detail,
    }
}
fn map_proxy_err(err: Pe, secret: &str) -> Re {
    let m = || sanitize_error_message(&err.to_string(), &[secret]);
    match err {
        Pe::InvalidUrl(_) | Pe::InvalidPath(_) | Pe::InvalidMethod(_) | Pe::InvalidRequest(_) => {
            Re::InvalidInput(m())
        }
        Pe::HttpStatus(status) => Re::HttpStatus {
            status,
            detail: None,
        },
        Pe::InvalidResponse(_) => Re::InvalidResponse(m()),
        Pe::RedirectBlocked(_) | Pe::Transport(_) => Re::Transport(m()),
    }
}
fn mk_req(m: &str, p: &str, q: Option<String>) -> ProxyRequest {
    let mut r = ProxyRequest::default();
    (r.method, r.path, r.query) = (m.into(), p.into(), q);
    r
}
fn send_raw(t: &Rt, req: &ProxyRequest, cap: usize) -> Res<ProxyResponse> {
    let most = if req.path == READ_TEXT_PATH {
        MAX_TEXT_BODY_BYTES
    } else {
        MAX_DOWNLOAD_BODY_BYTES
    };
    if cap == 0 || cap > most {
        return Err(bad("response size limit out of range"));
    }
    if req.body.len() > max_request_body_bytes(&req.path) {
        return Err(bad("request body too large"));
    }
    let res = if cap == MAX_PROXY_BODY_BYTES {
        t.client.forward(req)
    } else {
        let rt = shared_runtime()
            .ok_or_else(|| Re::Transport("background runtime unavailable".into()))?;
        if tokio::runtime::Handle::try_current().is_ok() {
            let (cl, rq) = (t.client.clone(), req.clone());
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            rt.spawn(async move {
                let _ = tx.send(cl.forward_async_with_limit(&rq, cap).await);
            });
            let exited = |_| Re::Transport("proxy runtime worker exited".into());
            rx.recv().map_err(exited)?
        } else {
            rt.block_on(t.client.forward_async_with_limit(req, cap))
        }
    };
    let resp = res.map_err(|e| map_proxy_err(e, &t.client.connection().token))?;
    if resp.body.len() > cap {
        return Err(Re::InvalidResponse("response body too large".into()));
    }
    Ok(resp)
}
fn parse_json(t: &Rt, path: &str, resp: &ProxyResponse) -> Res<Value> {
    if !(200..=299).contains(&resp.status) {
        return Err(http_err(t, resp));
    }
    let err = |_| Re::InvalidResponse(format!("invalid {path} response JSON"));
    serde_json::from_slice(&resp.body).map_err(err)
}
pub(crate) fn send_json(
    t: &Rt,
    m: &str,
    p: &str,
    q: Option<String>,
    b: Option<&Value>,
    c: usize,
) -> Res<Value> {
    let mut req = mk_req(m, p, q);
    if let Some(v) = b {
        let enc = serde_json::to_vec(v).map_err(|_| bad(format!("failed to encode {p}")))?;
        if enc.len() > MAX_PROXY_BODY_BYTES {
            return Err(bad(format!("{p} request too large")));
        }
        (req.content_type, req.body) = (Some("application/json".into()), enc);
    }
    parse_json(t, p, &send_raw(t, &req, c)?)
}
fn req_path_key(v: &Value, ep: &str) -> Res<()> {
    let ok = v["path"].as_str().is_some_and(|s| !s.trim().is_empty());
    ok.then_some(())
        .ok_or_else(|| Re::InvalidResponse(format!("missing path in {ep}")))
}
fn path_or(v: &Value, fb: &str) -> String {
    let s = v["path"].as_str().map(str::trim).filter(|s| !s.is_empty());
    s.unwrap_or(fb).to_owned()
}
fn safe_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let clean: String = base
        .chars()
        .filter(|&c| !c.is_control() && !matches!(c, '"' | ';'))
        .collect();
    let t = trunc_utf8(clean.trim(), 255).trim();
    if t.is_empty() || matches!(t, "." | "..") {
        "attachment".into()
    } else {
        t.to_owned()
    }
}
fn build_multipart(filename: &str, ct: OptS<'_>, bytes: &[u8]) -> Res<(String, Vec<u8>)> {
    if bytes.len() > MAX_UPLOAD_FILE_BYTES {
        return Err(bad("upload exceeds the 16 MiB file limit"));
    }
    let (ct, name) = (
        opt_s(ct, "content type")?.unwrap_or("application/octet-stream"),
        safe_filename(filename),
    );
    let bnd = loop {
        let seq = MULTIPART_SEQ.fetch_add(1, Ordering::Relaxed);
        let a = RandomState::new().hash_one((std::process::id(), seq));
        let b = RandomState::new().hash_one((seq.rotate_left(17), bytes.len()));
        let cand = format!("----wings-upload-{a:016x}{b:016x}");
        if !bytes.windows(cand.len()).any(|w| w == cand.as_bytes()) {
            break cand;
        }
    };
    let head = format!(
        "--{bnd}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: {ct}\r\n\r\n"
    );
    let tail = format!("\r\n--{bnd}--\r\n");
    let out = [head.as_bytes(), bytes, tail.as_bytes()].concat();
    Ok((format!("multipart/form-data; boundary={bnd}"), out))
}
fn text_body(path: &str, content: &str, sid: OptS<'_>) -> Res<(String, Map<String, Value>)> {
    let p = req_s(path, "path")?.to_owned();
    if content.len() > MAX_TEXT_SAVE_BYTES {
        return Err(bad("the text is larger than 8 MiB"));
    }
    let mut m = Map::from_iter([
        ("path".into(), p.clone().into()),
        ("content".into(), content.into()),
    ]);
    put_opt(&mut m, "session_id", sid)?;
    Ok((p, m))
}

macro_rules! simple_routes {
    ($(get_p $gn:ident => $gp:literal, $gc:expr;)* $(get $un:ident => $up:literal, $uc:expr;)* $(flag $fn_:ident ($fk:literal = $fv:literal) => $fp:literal, $fc:expr;)* $(post_empty $pn:ident => $pp:literal, $pc:expr;)* $(fs_get $sn:ident => $sp:literal, $sc:expr;)* $(up_du $dn:ident => $dp:literal;)* $(bin_get $bn:ident => $bp:literal;)*) => {
        $(pub(crate) fn $gn(t: &Rt) -> Res<Value> { t.get($gp, t.pq(), $gc) })*
        $(pub(crate) fn $un(t: &Rt) -> Res<Value> { t.get($up, None, $uc) })*
        $(pub(crate) fn $fn_(t: &Rt, on: bool) -> Res<Value> { t.get($fp, flag_q(t, $fk, $fv, on), $fc) })*
        $(pub(crate) fn $pn(t: &Rt) -> Res<Value> { t.post($pp, t.pq(), None, $pc) })*
        $(pub(crate) fn $sn(t: &Rt, p: &str, s: OptS<'_>) -> Res<Value> { t.get($sp, fs_path_q(t, p, s)?, $sc) })*
        $(pub(crate) fn $dn(t: &Rt, u: &str, f: OptS<'_>) -> Res<Value> { upload_data_url(t, $dp, u, f) })*
        $(pub(crate) fn $bn(t: &Rt, p: &FileFetchParams<'_>) -> Res<BinaryResponse> { fetch_file_bytes(t, $bp, p) })*
    };
}
simple_routes! {
    get_p fetch_elevenlabs_voices => "/api/audio/elevenlabs/voices", CAP_M;
    get_p fetch_voice_live_status => "/api/audio/voice-live/status", CAP_S;
    get_p fetch_default_cwd => "/api/fs/default-cwd", CAP_S;
    get fetch_update_active_work => "/api/hermes/update/active-work", CAP_S;
    get fetch_update_receipt => "/api/hermes/update/receipt", CAP_M;
    flag fetch_gemini_live_models("include_all" = "true") => "/api/audio/voice-live/gemini/models", CAP_M;
    flag fetch_chat_workspaces("scan" = "1") => "/api/chat/workspaces", CAP_M;
    flag check_hermes_update("force" = "true") => "/api/hermes/update/check", CAP_M;
    post_empty restart_gateway => "/api/gateway/restart", CAP_S;
    fs_get preflight_report_export => "/api/fs/export-report/preflight", CAP_S;
    up_du upload_chat_image => "/api/chat/image-upload";
    up_du upload_chat_media => "/api/chat/media-upload";
    bin_get download_fs_file => "/api/fs/download";
    bin_get stream_file => "/api/files/stream";
}

/// `POST /api/audio/stt-lease` (inherits `HttpProxyClient`'s 30 s timeout).
pub(crate) fn set_stt_lease(t: &Rt, lease: &str, active: bool) -> Res<Value> {
    let b = json!({ "lease": req_s(lease, "lease")?, "active": active });
    t.post_p("/api/audio/stt-lease", &b, CAP_S)
}
/// `POST /api/audio/voice-live/session` (preserves `sdp` byte-exact, including trailing CRLF).
pub(crate) fn create_voice_live_session(t: &Rt, p: &VoiceLiveSessionParams<'_>) -> Res<Value> {
    let eng = opt_s(p.engine, "engine")?.unwrap_or("gpt-live");
    let mut m = Map::from_iter([("engine".into(), eng.into())]);
    if let Some(sdp) = p.sdp {
        if sdp.len() > MAX_PROXY_BODY_BYTES {
            return Err(bad("SDP offer too large"));
        }
        m.insert("sdp".into(), sdp.into());
    }
    if let Some(h) = p.history {
        m.insert("history".into(), Value::Array(h.to_vec()));
    }
    for (k, v) in [
        ("model", p.model),
        ("voice", p.voice),
        ("resume_handle", p.resume_handle),
    ] {
        put_opt(&mut m, k, v)?;
    }
    if p.no_search {
        m.insert("no_search".into(), true.into());
    }
    t.post_p("/api/audio/voice-live/session", &Value::Object(m), CAP_M)
}
pub(crate) fn release_voice_live_session(t: &Rt, engine: OptS<'_>, id: &str) -> Res<Value> {
    let eng = opt_s(engine, "engine")?.unwrap_or("gpt-live");
    let b = json!({ "engine": eng, "release_id": req_s(id, "release_id")? });
    t.post_p("/api/audio/voice-live/release", &b, CAP_S)
}
pub(crate) fn upload_chat_file(t: &Rt, name: &str, ct: OptS<'_>, bytes: &[u8]) -> Res<Value> {
    let (ctype, body) = build_multipart(name, ct, bytes)?;
    let ep = FILE_UPLOAD_PATH;
    let mut req = mk_req("POST", ep, t.pq());
    (req.content_type, req.body) = (Some(ctype), body);
    let v = parse_json(t, ep, &send_raw(t, &req, CAP_S)?)?;
    req_path_key(&v, ep)?;
    Ok(v)
}
fn upload_data_url(t: &Rt, ep: &str, data_url: &str, filename: OptS<'_>) -> Res<Value> {
    let s = data_url.trim();
    if s.len() > MAX_PROXY_BODY_BYTES {
        return Err(bad("upload exceeds 4 MiB proxy limit"));
    }
    let ok_pfx = s.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:"));
    let Some((h, body)) = (!has_ctrl(s) && ok_pfx)
        .then(|| s.split_once(','))
        .flatten()
    else {
        return Err(bad("data_url must be a base64 data URL"));
    };
    if !h.to_ascii_lowercase().contains(";base64") || body.is_empty() {
        return Err(bad("data_url must be non-empty base64"));
    }
    let mut m = Map::from_iter([("data_url".into(), s.into())]);
    if let Some(n) = opt_s(filename, "filename")? {
        m.insert("filename".into(), safe_filename(n).into());
    }
    let v = t.post_p(ep, &Value::Object(m), CAP_S)?;
    req_path_key(&v, ep)?;
    Ok(v)
}
pub(crate) fn stat_fs_path(t: &Rt, path: &str, sid: OptS<'_>) -> Res<Value> {
    let ep = "/api/fs/stat";
    let v = t.get(ep, fs_path_q(t, path, sid)?, CAP_S)?;
    req_path_key(&v, ep)?;
    if v["size"].as_u64().is_none() {
        return Err(Re::InvalidResponse(format!("missing size in {ep}")));
    }
    Ok(v)
}
pub(crate) fn rename_fs_path(t: &Rt, path: &str, new_name: &str) -> Res<String> {
    let (p, n) = (req_s(path, "path")?, check_entry_name(new_name)?);
    let b = json!({ "path": p, "name": n });
    Ok(path_or(&t.post_p("/api/fs/rename", &b, CAP_S)?, p))
}
pub(crate) fn write_fs_text(t: &Rt, path: &str, text: &str, sid: OptS<'_>) -> Res<String> {
    let (p, m) = text_body(path, text, sid)?;
    Ok(path_or(
        &t.post_p("/api/fs/write-text", &Value::Object(m), CAP_S)?,
        &p,
    ))
}
pub(crate) fn export_report(
    t: &Rt,
    p: &str,
    s: &str,
    fs: &[ReportFormat],
    id: OptS<'_>,
) -> Res<Value> {
    let (_, mut m) = text_body(p, s, id)?;
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for f in fs {
        if seen.insert(f.as_str()) {
            out.push(f.as_str().into());
        }
    }
    if out.is_empty() {
        return Err(bad("at least one export format is required"));
    }
    m.insert("formats".into(), Value::Array(out));
    t.post_p("/api/fs/export-report", &Value::Object(m), CAP_M)
}
pub(crate) fn mint_file_ticket(t: &Rt, r: FileTicketRoute, p: &str, id: OptS<'_>) -> Res<String> {
    let mut m = json!({ "route": r.as_str(), "path": req_s(p, "path")? });
    let obj = m.as_object_mut().expect("object");
    if let Some(prof) = t.profile.as_deref() {
        obj.insert("profile".into(), prof.into());
    }
    put_opt(obj, "session_id", id)?;
    let v = t.post("/api/files/ticket", None, Some(&m), CAP_T)?;
    let err = || Re::InvalidResponse("missing or invalid file ticket".into());
    Ok(check_ticket(v["ticket"].as_str().ok_or_else(err)?, true)?.to_owned())
}
fn fetch_file_bytes(t: &Rt, ep: &str, p: &FileFetchParams<'_>) -> Res<BinaryResponse> {
    let range = check_range(p.range)?;
    let mut q = Query::default();
    q.push("path", req_s(p.path, "path")?);
    q.prof(t);
    q.opt("session_id", p.session_id)?;
    if let Some(tk) = p.ticket {
        q.push("ticket", check_ticket(tk, false)?);
    }
    let mut req = mk_req("GET", ep, q.done());
    if let Some(r) = range {
        req.extra_headers.push(("range".into(), r.into()));
    }
    let r = send_raw(t, &req, p.max_bytes)?;
    if !matches!(r.status, 200 | 206) {
        return Err(http_err(t, &r));
    }
    Ok(BinaryResponse {
        status: r.status,
        content_type: r.content_type,
        headers: r.extra_headers,
        body: r.body,
    })
}
/// `POST /api/files/mkdir` (upstream has no `/api/fs/mkdir` route).
pub(crate) fn mkdir_files(t: &Rt, path: &str) -> Res<String> {
    let p = req_s(path, "path")?;
    let b = json!({ "path": p });
    Ok(path_or(&t.post_p("/api/files/mkdir", &b, CAP_S)?, p))
}
pub(crate) fn fetch_git_file_diff(t: &Rt, repo: &str, file: &str) -> Res<String> {
    let mut q = Query::default();
    q.push("path", req_s(repo, "path")?);
    q.push("file", req_s(file, "file")?);
    let v = t.get("/api/git/file-diff", q.done(), CAP_L)?;
    Ok(v["diff"].as_str().unwrap_or_default().to_owned())
}
/// `GET /api/media/proxy?url=...` (accepts `data_url`, `dataUrl`, or bare string JSON body).
pub(crate) fn fetch_media_proxy_data_url(t: &Rt, url: &str) -> Res<String> {
    let q = Some(format!("url={}", percent_encode(check_http_url(url)?)));
    let v = t.get("/api/media/proxy", q, MAX_MEDIA_PROXY_BODY_BYTES)?;
    let raw = v
        .as_str()
        .or_else(|| v["data_url"].as_str())
        .or_else(|| v["dataUrl"].as_str());
    let ok = raw
        .map(str::trim)
        .filter(|s| s.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")));
    ok.map(str::to_owned)
        .ok_or_else(|| Re::InvalidResponse("missing data_url in media proxy".into()))
}
pub(crate) fn fetch_media_proxy_thumb(t: &Rt, url: &str) -> Option<mf::CachedThumb> {
    mf::decode_data_image(&fetch_media_proxy_data_url(t, url).ok()?)
}
pub(crate) fn search_sessions(t: &Rt, p: &SessionSearchQuery<'_>) -> Res<Value> {
    let Some(trimmed) = opt_s(Some(p.query), "search query")? else {
        return Ok(json!({ "results": [] }));
    };
    let mut q = Query::default();
    q.push("q", trimmed);
    if let Some(lim) = p.limit {
        q.push("limit", &lim.clamp(1, 100).to_string());
    }
    q.prof(t);
    for (k, v) in [
        ("source", p.source),
        ("sources", p.sources),
        ("exclude_sources", p.exclude_sources),
    ] {
        q.opt(k, v)?;
    }
    t.get("/api/sessions/search", q.done(), CAP_M)
}
pub(crate) fn backfill_session_owners(t: &Rt) -> Res<Value> {
    let b = t
        .profile
        .as_deref()
        .map_or_else(|| json!({}), |p| json!({ "profile": p }));
    t.post("/api/sessions/owner-backfill", None, Some(&b), CAP_S)
}
pub(crate) fn scan_session_pull_requests(t: &Rt, ids: &[&str]) -> Res<Value> {
    let (mut seen, mut wanted) = (HashSet::new(), Vec::<Value>::new());
    for &raw in ids {
        if let Some(id) = opt_s(Some(raw), "session ID")?
            && seen.insert(id)
        {
            wanted.push(id.into());
        }
        if wanted.len() == MAX_PR_SCAN_IDS {
            break;
        }
    }
    if wanted.is_empty() {
        return Ok(json!({ "pull_requests": {}, "scanned": [] }));
    }
    t.post_p(
        "/api/profiles/sessions/pull-requests",
        &json!({ "ids": wanted }),
        CAP_M,
    )
}
pub(crate) fn start_hermes_update(t: &Rt, p: &UpdateParams<'_>) -> Res<Value> {
    let mut m = Map::new();
    for (k, on) in [("force", p.force), ("escalate", p.escalate)] {
        if on {
            m.insert(k.into(), true.into());
        }
    }
    put_opt(&mut m, "action_id", p.action_id)?;
    let b = (!m.is_empty()).then_some(Value::Object(m));
    t.post("/api/hermes/update", None, b.as_ref(), CAP_S)
}
pub(crate) fn cancel_hermes_update(t: &Rt, action_id: OptS<'_>) -> Res<Value> {
    let b = opt_s(action_id, "action_id")?.map(|a| json!({ "action_id": a }));
    t.post("/api/hermes/update/cancel", None, b.as_ref(), CAP_S)
}
pub(crate) fn set_hermes_update_channel(t: &Rt, ch: UpdateChannel) -> Res<Value> {
    let b = json!({ "channel": ch.as_str() });
    t.post_p("/api/hermes/update/channel", &b, CAP_M)
}
pub(crate) fn fetch_logs(t: &Rt, p: &LogsQuery<'_>) -> Res<Value> {
    let mut q = Query::default();
    q.opt("file", p.file)?;
    if let Some(n) = p.lines {
        q.push("lines", &n.max(1).to_string());
    }
    for (k, raw) in [("level", p.level), ("component", p.component)] {
        if let Some(v) = opt_s(raw, k)?.filter(|v| !v.eq_ignore_ascii_case("all")) {
            q.push(k, v);
        }
    }
    q.opt("search", p.search)?;
    q.prof(t);
    t.get("/api/logs", q.done(), CAP_L)
}

macro_rules! keep { ($($x:expr);+ $(;)?) => { $(let _ = $x;)+ }; }
const _: fn() = || {
    type Spawn = fn(Rt, &str, fn(&Rt)) -> Res<async_channel::Receiver<()>>;
    keep! {
        Rt::spawn_blocking as Spawn; Re::is_missing_route; Rt::from_shared; Rt::capture;
        Rt::with_profile; Rt::is_stale_shared; Rt::is_stale; FileTicketRoute::Download;
        FileTicketRoute::Stream; UpdateChannel::Stable; UpdateChannel::Canary; UpdateChannel::Main;
        ReportFormat::Md; ReportFormat::Docx; ReportFormat::Pdf; BinaryResponse::header;
        fetch_elevenlabs_voices; set_stt_lease; fetch_voice_live_status; create_voice_live_session;
        release_voice_live_session; fetch_gemini_live_models; upload_chat_file; upload_chat_image;
        upload_chat_media; fetch_chat_workspaces; stat_fs_path; rename_fs_path; write_fs_text;
        preflight_report_export; export_report; fetch_default_cwd; mint_file_ticket;
        download_fs_file; stream_file; mkdir_files; fetch_git_file_diff; fetch_media_proxy_thumb;
        mf::fetch_media_proxy_thumb; search_sessions; backfill_session_owners;
        scan_session_pull_requests; start_hermes_update; fetch_update_active_work;
        cancel_hermes_update; set_hermes_update_channel; check_hermes_update; fetch_update_receipt;
        restart_gateway; fetch_logs;
        |t: &Rt, b: &BinaryResponse| { let _ = (&t.connection_id, b.status, &b.content_type, &b.body); }
    }
};

#[cfg(test)]
#[path = "live_rest_ext_tests.rs"]
mod tests;
