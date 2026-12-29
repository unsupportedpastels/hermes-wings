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
pub(crate) const MAX_SMALL_JSON_BYTES: usize = 256 * 1024;
pub(crate) const MAX_STANDARD_JSON_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_LARGE_JSON_BYTES: usize = MAX_PROXY_BODY_BYTES;
pub(crate) const MAX_MEDIA_PROXY_BODY_BYTES: usize = mf::MAX_READ_DATA_URL_BODY_BYTES;
const CAP_S: usize = MAX_SMALL_JSON_BYTES;
const CAP_M: usize = MAX_STANDARD_JSON_BYTES;
static MULTIPART_SEQ: AtomicU64 = AtomicU64::new(1);
type OptS<'a> = Option<&'a str>;
type Res<T> = Result<T, RestError>;
type Rt = RestTarget;
type Re = RestError;
type Hpc = HttpProxyClient;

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
    pub(crate) session_id: Option<String>,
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
            session_id: None,
        })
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
    fn binding_matches(&self, cur: Option<&Hpc>) -> bool {
        let (u, p) = (&self.client.connection().url, &self.captured_profile);
        cur.is_some_and(|c| c.connection().url == *u && norm_profile(&c.connection().profile) == p)
    }
    pub(crate) fn is_stale(&self, ws: &WingsWorkspace) -> bool {
        let cur = ws.secondary.upstream().http_client();
        let active = norm_profile(&ws.workspace.active_profile);
        let moved = self.captured_active.as_deref().is_some_and(|p| p != active);
        let changed_machine = self
            .connection_id
            .as_deref()
            .is_some_and(|id| id != ws.workspace.connection_id.trim());
        ws.is_stale_conn(self.connection_generation)
            || moved
            || changed_machine
            || !self.binding_matches(cur.as_ref())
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
    enum ReportFormat { Md => "md", Docx => "docx", Pdf => "pdf" };
    #[Clone, Debug, PartialEq, Eq] struct BinaryResponse { status: u16, content_type: String, headers: Vec<(String, String)>, body: Vec<u8> };
    #[Clone, Copy, Debug] struct FileFetchParams<'a> { path: &'a str, session_id: OptS<'a>, ticket: OptS<'a>, range: OptS<'a>, max_bytes: usize };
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
    get_p fetch_default_cwd => "/api/fs/default-cwd", CAP_S;
    flag check_hermes_update("force" = "true") => "/api/hermes/update/check", CAP_M;
    post_empty restart_gateway => "/api/gateway/restart", CAP_S;
    fs_get preflight_report_export => "/api/fs/export-report/preflight", CAP_S;
    bin_get download_fs_file => "/api/fs/download";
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
#[cfg(test)]
#[path = "live_rest_ext_tests.rs"]
mod tests;
