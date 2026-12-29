//! Request cases for the loopback REST transport tests. These paths are not
//! native commands: exercise them only against the test server, through the
//! same query, body, size, forwarding and error handling as native requests.
use super::*;
pub(super) use crate::upstream::SharedHttpProxy;

pub(super) const MAX_TICKET_JSON_BYTES: usize = 64 * 1024;
pub(super) const MAX_PR_SCAN_IDS: usize = 2_000;
const CAP_T: usize = MAX_TICKET_JSON_BYTES;
const CAP_L: usize = MAX_LARGE_JSON_BYTES;
type Sh = SharedHttpProxy;

impl RestTarget {
    /// Snapshots `shared` under one read lock and releases it immediately.
    pub(super) fn from_shared(s: &Sh, g: u64, p: OptS<'_>, c: OptS<'_>) -> Res<Option<Self>> {
        let cl = s.read().unwrap_or_else(|e| e.into_inner()).clone();
        cl.map(|client| Self::new(client, p, c, g)).transpose()
    }
    /// Overrides the request profile query/body field without altering the captured client binding.
    pub(super) fn with_profile(&self, prof: OptS<'_>) -> Res<Self> {
        Ok(Self {
            profile: scope(prof, 256, "profile")?,
            ..self.clone()
        })
    }
    pub(super) fn is_stale_shared(&self, shared: &Sh, cur_gen: u64) -> bool {
        let guard = shared.read().unwrap_or_else(|e| e.into_inner());
        self.connection_generation != cur_gen || !self.binding_matches(guard.as_ref())
    }
}

def_types! {
    enum FileTicketRoute { Download => "download", Stream => "stream" };
    enum UpdateChannel { Canary => "canary" };
    #[Clone, Debug, Default] struct VoiceLiveSessionParams<'a> { engine: OptS<'a>, sdp: OptS<'a>, history: Option<&'a [Value]>, model: OptS<'a>, voice: OptS<'a>, resume_handle: OptS<'a>, no_search: bool };
    #[Clone, Copy, Debug, Default] struct UpdateParams<'a> { force: bool, escalate: bool, action_id: OptS<'a> };
    #[Clone, Copy, Debug, Default] struct LogsQuery<'a> { file: OptS<'a>, lines: Option<usize>, level: OptS<'a>, component: OptS<'a>, search: OptS<'a> };
    #[Clone, Copy, Debug, Default] struct SessionSearchQuery<'a> { query: &'a str, limit: Option<usize>, source: OptS<'a>, sources: OptS<'a>, exclude_sources: OptS<'a> };
}
impl BinaryResponse {
    pub(super) fn header(&self, name: &str) -> OptS<'_> {
        let h = self
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name));
        h.map(|(_, v)| v.trim()).filter(|v| !v.is_empty())
    }
}

fn check_entry_name(raw: &str) -> Res<&str> {
    let err = || bad("invalid entry name");
    let t = req_s(raw, "entry name").map_err(|_| err())?;
    (!matches!(t, "." | "..") && !t.contains(['/', '\\']))
        .then_some(t)
        .ok_or_else(err)
}

simple_routes! {
    get_p fetch_elevenlabs_voices => "/api/audio/elevenlabs/voices", CAP_M;
    get_p fetch_voice_live_status => "/api/audio/voice-live/status", CAP_S;
    get fetch_update_active_work => "/api/hermes/update/active-work", CAP_S;
    get fetch_update_receipt => "/api/hermes/update/receipt", CAP_M;
    flag fetch_gemini_live_models("include_all" = "true") => "/api/audio/voice-live/gemini/models", CAP_M;
    flag fetch_chat_workspaces("scan" = "1") => "/api/chat/workspaces", CAP_M;
    up_du upload_chat_image => "/api/chat/image-upload";
    up_du upload_chat_media => "/api/chat/media-upload";
    bin_get stream_file => "/api/files/stream";
}

/// `POST /api/audio/stt-lease` (inherits `HttpProxyClient`'s 30 s timeout).
pub(super) fn set_stt_lease(t: &Rt, lease: &str, active: bool) -> Res<Value> {
    let b = json!({ "lease": req_s(lease, "lease")?, "active": active });
    t.post_p("/api/audio/stt-lease", &b, CAP_S)
}
/// `POST /api/audio/voice-live/session` (preserves `sdp` byte-exact, including trailing CRLF).
pub(super) fn create_voice_live_session(t: &Rt, p: &VoiceLiveSessionParams<'_>) -> Res<Value> {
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
pub(super) fn release_voice_live_session(t: &Rt, engine: OptS<'_>, id: &str) -> Res<Value> {
    let eng = opt_s(engine, "engine")?.unwrap_or("gpt-live");
    let b = json!({ "engine": eng, "release_id": req_s(id, "release_id")? });
    t.post_p("/api/audio/voice-live/release", &b, CAP_S)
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
pub(super) fn stat_fs_path(t: &Rt, path: &str, sid: OptS<'_>) -> Res<Value> {
    let ep = "/api/fs/stat";
    let v = t.get(ep, fs_path_q(t, path, sid)?, CAP_S)?;
    req_path_key(&v, ep)?;
    if v["size"].as_u64().is_none() {
        return Err(Re::InvalidResponse(format!("missing size in {ep}")));
    }
    Ok(v)
}
pub(super) fn rename_fs_path(t: &Rt, path: &str, new_name: &str) -> Res<String> {
    let (p, n) = (req_s(path, "path")?, check_entry_name(new_name)?);
    let b = json!({ "path": p, "name": n });
    Ok(path_or(&t.post_p("/api/fs/rename", &b, CAP_S)?, p))
}
pub(super) fn mint_file_ticket(t: &Rt, r: FileTicketRoute, p: &str, id: OptS<'_>) -> Res<String> {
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
pub(super) fn fetch_git_file_diff(t: &Rt, repo: &str, file: &str) -> Res<String> {
    let mut q = Query::default();
    q.push("path", req_s(repo, "path")?);
    q.push("file", req_s(file, "file")?);
    let v = t.get("/api/git/file-diff", q.done(), CAP_L)?;
    Ok(v["diff"].as_str().unwrap_or_default().to_owned())
}
pub(super) fn search_sessions(t: &Rt, p: &SessionSearchQuery<'_>) -> Res<Value> {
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
pub(super) fn backfill_session_owners(t: &Rt) -> Res<Value> {
    let b = t
        .profile
        .as_deref()
        .map_or_else(|| json!({}), |p| json!({ "profile": p }));
    t.post("/api/sessions/owner-backfill", None, Some(&b), CAP_S)
}
pub(super) fn scan_session_pull_requests(t: &Rt, ids: &[&str]) -> Res<Value> {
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
pub(super) fn start_hermes_update(t: &Rt, p: &UpdateParams<'_>) -> Res<Value> {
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
pub(super) fn cancel_hermes_update(t: &Rt, action_id: OptS<'_>) -> Res<Value> {
    let b = opt_s(action_id, "action_id")?.map(|a| json!({ "action_id": a }));
    t.post("/api/hermes/update/cancel", None, b.as_ref(), CAP_S)
}
pub(super) fn set_hermes_update_channel(t: &Rt, ch: UpdateChannel) -> Res<Value> {
    let b = json!({ "channel": ch.as_str() });
    t.post_p("/api/hermes/update/channel", &b, CAP_M)
}
pub(super) fn fetch_logs(t: &Rt, p: &LogsQuery<'_>) -> Res<Value> {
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

pub(super) fn fetch_media_proxy_thumb(t: &Rt, url: &str) -> Option<mf::CachedThumb> {
    mf::decode_data_image(&fetch_media_proxy_data_url(t, url).ok()?)
}
