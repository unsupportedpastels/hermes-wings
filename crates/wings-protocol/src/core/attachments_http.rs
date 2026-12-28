//! HTTP attachment uploads for canonical gateways (`/api/chat/image-upload` and
//! `/api/chat/media-upload`, matching Desktop pin `584faaea` `upload-server-image.ts`
//! and `attach-media.ts:97-100`), with per-binding WebSocket fallback on older gateways.
//!
//! General files stay on WebSocket `file.attach` (matching Desktop Electron, because
//! `/api/chat/file-upload` is gated on the `browser_files` webapp surface).

use std::collections::HashMap;
use std::sync::{Arc, mpsc};

use serde_json::{Value, json};
use tokio::task::AbortHandle;

use crate::api::Connection;
use crate::http_proxy::{
    HttpProxyClient, IMAGE_UPLOAD_PATH, MEDIA_UPLOAD_PATH, ProxyRequest, spawn_on_pool,
};

use super::{Action, Client, Kind, Local, Phase, Upload};

const MAX_UPLOAD_RESPONSE_BYTES: usize = 64 * 1024;

struct Inflight {
    binding: u64,
    session: String,
    handle: AbortHandle,
}

enum HttpOutcome {
    Ok(Value),
    Fallback,
    Err(String),
}

struct HttpDone {
    binding: u64,
    session: String,
    local_id: u64,
    kind: Kind,
    is_preupload: bool,
    outcome: HttpOutcome,
}

#[derive(Default)]
pub(super) struct HttpUploads {
    inflight: HashMap<u64, Inflight>,
    active_attach: Option<(u64, Upload)>,
    tx: Option<mpsc::Sender<HttpDone>>,
    rx: Option<mpsc::Receiver<HttpDone>>,
    fallback_binding: Option<u64>,
    image_fallback: bool,
    media_fallback: bool,
}

impl Drop for HttpUploads {
    fn drop(&mut self) {
        self.abort_all();
    }
}

impl HttpUploads {
    fn channel(&mut self) -> mpsc::Sender<HttpDone> {
        if let Some(tx) = &self.tx {
            return tx.clone();
        }
        let (tx, rx) = mpsc::channel();
        self.tx = Some(tx.clone());
        self.rx = Some(rx);
        tx
    }

    fn is_fallback(&self, binding: u64, kind: Kind) -> bool {
        if self.fallback_binding != Some(binding) {
            return false;
        }
        match kind {
            Kind::Image => self.image_fallback,
            Kind::Media => self.media_fallback,
            Kind::File => true,
        }
    }

    fn mark_fallback(&mut self, binding: u64, kind: Kind) {
        if self.fallback_binding != Some(binding) {
            self.fallback_binding = Some(binding);
            self.image_fallback = false;
            self.media_fallback = false;
        }
        match kind {
            Kind::Image => self.image_fallback = true,
            Kind::Media => self.media_fallback = true,
            Kind::File => {}
        }
    }

    pub(super) fn has_inflight(&self, binding: u64, session: &str, local_id: u64) -> bool {
        self.inflight
            .get(&local_id)
            .is_some_and(|e| e.binding == binding && e.session == session)
    }

    pub(super) fn abort(&mut self, local_id: u64) {
        if let Some(entry) = self.inflight.remove(&local_id) {
            entry.handle.abort();
        }
        if self
            .active_attach
            .as_ref()
            .is_some_and(|(id, _)| *id == local_id)
        {
            self.active_attach = None;
        }
    }

    pub(super) fn abort_ids(&mut self, ids: impl IntoIterator<Item = u64>) {
        for id in ids {
            self.abort(id);
        }
    }

    pub(super) fn abort_active_attach(&mut self) {
        if let Some((id, _)) = self.active_attach.take()
            && let Some(entry) = self.inflight.remove(&id)
        {
            entry.handle.abort();
        }
    }

    pub(super) fn abort_all(&mut self) {
        self.active_attach = None;
        for (_, entry) in self.inflight.drain() {
            entry.handle.abort();
        }
    }

    fn drain(&mut self) -> Vec<HttpDone> {
        let Some(rx) = &self.rx else {
            return Vec::new();
        };
        let mut out = Vec::new();
        while let Ok(done) = rx.try_recv() {
            out.push(done);
        }
        out
    }
}

fn upload_mime(kind: Kind, name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, s)| s.to_ascii_lowercase())
        .unwrap_or_default();
    match kind {
        Kind::Image => match ext.as_str() {
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            _ => "image/png",
        },
        // Matches hermes_cli/web_routers/files.py _CHAT_MEDIA_MIMES.
        Kind::Media => match ext.as_str() {
            "wav" => "audio/wav",
            "mp3" => "audio/mpeg",
            "m4a" => "audio/mp4",
            "aac" => "audio/aac",
            "ogg" | "oga" | "opus" => "audio/ogg",
            "flac" => "audio/flac",
            "weba" => "audio/webm",
            "aiff" | "aif" => "audio/aiff",
            "amr" => "audio/amr",
            "mp4" | "m4v" => "video/mp4",
            "mov" => "video/quicktime",
            "webm" => "video/webm",
            "mkv" => "video/x-matroska",
            "avi" => "video/x-msvideo",
            "mpeg" | "mpg" => "video/mpeg",
            "3gp" => "video/3gpp",
            "wmv" => "video/x-ms-wmv",
            "flv" => "video/x-flv",
            _ => "application/octet-stream",
        },
        Kind::File => "application/octet-stream",
    }
}

fn upload_path(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::Image => Some(IMAGE_UPLOAD_PATH),
        Kind::Media => Some(MEDIA_UPLOAD_PATH),
        Kind::File => None,
    }
}

fn parse_http_response(kind: Kind, session: &str, status: u16, body: &[u8]) -> HttpOutcome {
    if matches!(status, 404 | 405 | 501) {
        let text = String::from_utf8_lossy(body);
        if text.to_ascii_lowercase().contains("profile was deleted") {
            return HttpOutcome::Err("Profile was deleted during upload".into());
        }
        return HttpOutcome::Fallback;
    }
    let parsed: Option<Value> = serde_json::from_slice(body).ok();
    if !(200..300).contains(&status) {
        let detail = parsed
            .as_ref()
            .and_then(|v| v["detail"].as_str().or_else(|| v["message"].as_str()))
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("HTTP {status}"));
        return HttpOutcome::Err(detail);
    }
    let Some(v) = parsed else {
        return HttpOutcome::Err("invalid gateway receipt".into());
    };
    let path = v["path"].as_str().unwrap_or("").trim();
    let mime = v["mime_type"]
        .as_str()
        .or_else(|| v["mime"].as_str())
        .unwrap_or("")
        .trim();
    let valid_mime = match kind {
        Kind::Image => mime.starts_with("image/"),
        Kind::Media => mime.starts_with("audio/") || mime.starts_with("video/"),
        Kind::File => false,
    };
    if path.is_empty() || !valid_mime {
        return HttpOutcome::Err("invalid gateway receipt".into());
    }
    HttpOutcome::Ok(json!({
        "attached": true,
        "session_id": session,
        "path": path,
        "mime": mime,
    }))
}

fn build_request(item: &Local, path: &str, profile: &str) -> Result<ProxyRequest, String> {
    let mime = upload_mime(item.kind, &item.name);
    let data_url = format!("data:{mime};base64,{}", item.encoded);
    let body = serde_json::to_vec(&json!({
        "data_url": data_url,
        "filename": item.name,
    }))
    .map_err(|_| "Could not encode attachment".to_owned())?;
    let query = (!profile.is_empty()).then(|| {
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        ser.append_pair("profile", profile);
        ser.finish()
    });
    Ok(ProxyRequest {
        method: "POST".into(),
        path: path.into(),
        query,
        content_type: Some("application/json".into()),
        profile: (!profile.is_empty()).then(|| profile.to_owned()),
        connection_id: None,
        extra_headers: Vec::new(),
        body,
    })
}

impl Client {
    /// Registers a callback invoked when a background HTTP attachment upload settles.
    pub fn set_upload_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.upload_wake = Some(wake);
    }

    fn http_target(&self, binding: u64, kind: Kind) -> Option<(&'static str, Connection)> {
        if !self.is_canonical_gateway() || self.files.http.is_fallback(binding, kind) {
            return None;
        }
        let path = upload_path(kind)?;
        let conn = self
            .connection
            .as_ref()
            .filter(|c| !c.url.trim().is_empty())?
            .clone();
        Some((path, conn))
    }

    pub(super) fn try_start_http_upload_at(
        &mut self,
        binding: u64,
        session: &str,
        idx: usize,
        from_send: bool,
        attach: Option<Upload>,
    ) -> Result<(), Option<Upload>> {
        let (kind, local_id, req) = {
            let item = if from_send {
                &self.files.send_items()[idx]
            } else {
                &self.files.local[idx]
            };
            let Some((path, _)) = self.http_target(binding, item.kind) else {
                return Err(attach);
            };
            let Ok(req) = build_request(item, path, self.profile()) else {
                return Err(attach);
            };
            (item.kind, item.id, req)
        };
        let Some((_, conn)) = self.http_target(binding, kind) else {
            return Err(attach);
        };
        let Ok(client) = HttpProxyClient::new(conn) else {
            return Err(attach);
        };
        let tx = self.files.http.channel();
        let wake = self.upload_wake.clone();
        let session_owned = session.to_owned();
        let is_preupload = attach.is_none();
        let handle = spawn_on_pool(async move {
            let outcome = match client
                .forward_async_with_limit(&req, MAX_UPLOAD_RESPONSE_BYTES)
                .await
            {
                Ok(resp) => parse_http_response(kind, &session_owned, resp.status, &resp.body),
                // A dropped POST response does not mean the file was refused.
                Err(crate::http_proxy::ProxyError::Transport(reason)) => {
                    HttpOutcome::Err(format!("{reason}; outcome unknown"))
                }
                Err(err) => HttpOutcome::Err(err.to_string()),
            };
            let _ = tx.send(HttpDone {
                binding,
                session: session_owned,
                local_id,
                kind,
                is_preupload,
                outcome,
            });
            if let Some(wake) = wake {
                wake();
            }
        });
        let Ok(handle) = handle else {
            return Err(attach);
        };
        self.files.http.abort(local_id);
        self.files.http.inflight.insert(
            local_id,
            Inflight {
                binding,
                session: session.to_owned(),
                handle,
            },
        );
        if let Some(upload) = attach {
            self.files.http.active_attach = Some((local_id, upload));
        }
        Ok(())
    }

    pub(super) fn drain_http_uploads(&mut self) -> bool {
        let done = self.files.http.drain();
        if done.is_empty() {
            return false;
        }
        for item in done {
            if self
                .files
                .http
                .inflight
                .get(&item.local_id)
                .is_some_and(|e| e.binding == item.binding && e.session == item.session)
            {
                self.files.http.inflight.remove(&item.local_id);
            }
            if item.is_preupload {
                self.finish_http_preupload(item);
            } else {
                self.finish_http_attach(item);
            }
        }
        true
    }

    fn finish_http_preupload(&mut self, done: HttpDone) {
        match done.outcome {
            HttpOutcome::Ok(v) => self.preuploaded(done.binding, done.session, done.local_id, v),
            HttpOutcome::Err(msg) => {
                self.preupload_failed(done.binding, done.session, done.local_id, &msg)
            }
            HttpOutcome::Fallback => {
                self.files.http.mark_fallback(done.binding, done.kind);
                if self.phase != Phase::Online
                    || self.binding != done.binding
                    || self.chat.id != done.session
                {
                    self.preupload_failed(
                        done.binding,
                        done.session,
                        done.local_id,
                        "chat changed during upload",
                    );
                    return;
                }
                let rpc = self
                    .files
                    .local
                    .iter()
                    .find(|f| f.id == done.local_id && f.pre_uploading && f.prepared.is_none())
                    .map(|f| f.params(&done.session));
                if let Some((method, params)) = rpc {
                    let a = Action::PreAttach {
                        binding: done.binding,
                        session: done.session,
                        local_id: done.local_id,
                    };
                    self.rpc(a, method, params);
                }
            }
        }
    }

    fn finish_http_attach(&mut self, done: HttpDone) {
        let Some((id, upload)) = self.files.http.active_attach.take() else {
            return;
        };
        if id != done.local_id || upload.binding != done.binding {
            self.files.http.active_attach = Some((id, upload));
            return;
        }
        match done.outcome {
            HttpOutcome::Ok(v) => self.uploaded(upload, v),
            HttpOutcome::Err(msg) => self.upload_failure(upload, &msg),
            HttpOutcome::Fallback => {
                self.files.http.mark_fallback(done.binding, done.kind);
                if !self.files.is_sending()
                    || self.phase != Phase::Online
                    || self.binding != upload.binding
                    || self.chat.id != upload.session
                {
                    return self.upload_failure(upload, "chat changed during upload");
                }
                let Some(item) = self.files.send_items().get(upload.index()) else {
                    return self.upload_failure(upload, "attachment changed during upload");
                };
                if item.id != done.local_id {
                    return self.upload_failure(upload, "attachment changed during upload");
                }
                let (method, params) = item.params(&upload.session);
                self.rpc(Action::Attach(upload), method, params);
            }
        }
    }
}

#[cfg(test)]
#[path = "attachments_http_tests.rs"]
mod http_tests;
