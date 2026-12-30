//! Pre-upload completion routing across draft, queued, edited, and stashed attachments.

use super::{
    Action, Attachment, Client, Files, Kind, Local, MAX_IMAGE, Phase, PreparedRef, ReplyTo, Upload,
    Value, chat, field, parse_prepared_ref, unsent,
};

pub(super) struct WaitingUpload {
    pub(super) upload: Upload,
    pub(super) local_id: u64,
}

impl Local {
    pub(in crate::core) fn saved(&self) -> unsent::SavedFile {
        unsent::SavedFile {
            name: self.name.clone(),
            path: self.path.clone(),
        }
    }
    pub(in crate::core) fn from_path(path: std::path::PathBuf) -> Result<Self, String> {
        Self::read(Attachment::Path(path), (MAX_IMAGE >> 20) as u16)
    }
}

impl Files {
    pub(in crate::core) fn sending(&self) -> Option<&str> {
        self.sending.as_deref()
    }
    pub(super) fn take_sending_raw(&mut self) -> Option<String> {
        self.sending.take()
    }
    pub(in crate::core) fn inflight_reply(&self) -> Option<&ReplyTo> {
        self.sending_reply.as_ref().or(self.creating_reply.as_ref())
    }
}

impl Client {
    pub(super) fn start_pending_preuploads(&mut self) {
        if self.phase != Phase::Online || self.chat.id.is_empty() || self.retry || self.opening() {
            return;
        }
        let (session, binding) = (self.chat.id.clone(), self.binding);
        let mut to_send = Vec::new();
        for (idx, item) in self.files.local.iter_mut().enumerate() {
            if item.prepared.is_none() && !item.pre_uploading && item.upload_error.is_none() {
                item.pre_uploading = true;
                to_send.push(idx);
            }
        }
        for idx in to_send {
            let local_id = self.files.local[idx].id;
            if self
                .try_start_http_upload_at(binding, &session, idx, false, None)
                .is_err()
            {
                let (method, params) = self.files.local[idx].params(&session);
                let a = Action::PreAttach {
                    binding,
                    session: session.clone(),
                    local_id,
                };
                self.rpc(a, method, params);
            }
        }
    }

    pub(super) fn start_single_attach(&mut self, upload: Upload) {
        let idx = upload.index();
        let (binding, session) = (upload.binding, upload.session.clone());
        if let Err(Some(upload)) =
            self.try_start_http_upload_at(binding, &session, idx, true, Some(upload))
        {
            let (method, params) = self.files.send_items()[idx].params(&session);
            self.rpc(Action::Attach(upload), method, params);
        }
    }

    fn has_inflight_preupload(&self, binding: u64, session: &str, local_id: u64) -> bool {
        if self.files.http.has_inflight(binding, session, local_id) {
            return true;
        }
        let owner = Some(self.view_id);
        self.pending.values().any(|p| {
            p.owner == owner
                && matches!(
                    &p.action,
                    Action::PreAttach { binding: b, session: s, local_id: id }
                        if *b == binding && s == session && *id == local_id
                )
        })
    }

    pub(super) fn drive_upload(&mut self, mut upload: Upload) {
        upload.advance(self.files.send_items());
        let len = self.files.send_items().len();
        if upload.index() >= len {
            let reply_to = self.files.take_sending_reply();
            let Some(text) = self.files.take_text() else {
                return;
            };
            let from_queue = self.queue.sending_entry.take();
            let direct = from_queue.is_none();
            self.post_prompt(text, Some(upload), reply_to, from_queue);
            self.promote_if_sent(direct);
            return;
        }
        let idx = upload.index();
        let (local_id, pre) = {
            let item = &self.files.send_items()[idx];
            (item.id, item.pre_uploading)
        };
        if pre && self.has_inflight_preupload(upload.binding, &upload.session, local_id) {
            self.files.waiting = Some(WaitingUpload { upload, local_id });
            return;
        }
        if let Some(item) = self.files.send_items_mut().get_mut(idx) {
            item.pre_uploading = false;
            item.upload_error = None;
        }
        if self.phase != Phase::Online || !self.idle() {
            return self.upload_failure(upload, "Not connected; upload not sent");
        }
        self.start_attach_rpc(upload);
    }

    fn fail_stale_waiting(&mut self, local_id: u64) {
        let stale = self.files.waiting.as_ref().is_some_and(|w| {
            w.local_id == local_id
                && (self.binding != w.upload.binding
                    || self.chat.id != w.upload.session
                    || self.chat.generation != w.upload.generation)
        });
        if stale && let Some(w) = self.files.waiting.take() {
            self.upload_failure(w.upload, "chat changed during upload");
        }
    }

    fn resume_waiting_upload(&mut self, local_id: u64) {
        if self
            .files
            .waiting
            .as_ref()
            .is_none_or(|w| w.local_id != local_id)
        {
            return;
        }
        let Some(w) = self.files.waiting.take() else {
            return;
        };
        if !self.files.is_sending() {
            return;
        }
        if self.phase != Phase::Online
            || self.binding != w.upload.binding
            || self.chat.generation != w.upload.generation
            || self.chat.id != w.upload.session
            || !self.idle()
        {
            return self.upload_failure(w.upload, "chat changed during upload");
        }
        let idx = w.upload.index();
        let Some(item) = self.files.send_items().get(idx) else {
            return self.upload_failure(w.upload, "attachment changed during upload");
        };
        if item.id != local_id {
            return self.upload_failure(w.upload, "attachment changed during upload");
        }
        if item.prepared.is_some() {
            self.drive_upload(w.upload);
        } else {
            // Desktop index.ts:530-555: when a joined eager upload fails, retry once at submit.
            if let Some(item) = self.files.send_items_mut().get_mut(idx) {
                item.upload_error = None;
            }
            self.start_attach_rpc(w.upload);
        }
    }

    fn can_cancel_direct_upload(&self) -> bool {
        let owner = Some(self.view_id);
        let has_submit = self.pending.values().any(|p| {
            p.owner == owner
                && matches!(
                    &p.action,
                    Action::Submit(_, orig) if !orig.as_deref().is_some_and(super::Original::is_rpc)
                )
        });
        self.files.is_sending()
            && self.creating.is_none()
            && self.queue.editing.is_none()
            && self.queue.sending_entry.is_none()
            && !self.files.has_split()
            && !has_submit
    }

    pub(super) fn cancel_direct_upload_keep_files(&mut self) -> bool {
        if !self.can_cancel_direct_upload() {
            return false;
        }
        let owner = Some(self.view_id);
        self.pending
            .retain(|_, p| !(p.owner == owner && matches!(p.action, Action::Attach(_))));
        self.files.http.abort_active_attach();
        self.files.waiting = None;
        self.files.clear_first();
        self.files.restore_inflight_reply();
        if let Some(text) = self.files.take_sending_raw() {
            self.recover(text);
        }
        self.error.clear();
        true
    }

    pub(super) fn remove_staged_file(&mut self, index: usize) {
        if index >= self.files.items().len() {
            return;
        }
        if !self.files_locked() || self.cancel_direct_upload_keep_files() {
            let local_id = self.files.items()[index].id;
            self.files.http.abort(local_id);
            self.files.remove_item(index);
            self.promote_failed_submission();
        }
    }

    fn update_preupload_matches(
        &mut self,
        local_id: u64,
        mut apply: impl FnMut(&mut Local),
    ) -> bool {
        for item in &mut self.files.local {
            if item.id == local_id {
                apply(item);
            }
        }
        let mut in_queue_entries = false;
        for entry in &mut self.queue.entries {
            for item in &mut entry.attachments {
                if item.id == local_id {
                    apply(item);
                    in_queue_entries = true;
                }
            }
        }
        if let Some(edit) = self.queue.editing.as_mut() {
            for item in &mut edit.prior_files {
                if item.id == local_id {
                    apply(item);
                }
            }
        }
        for item in &mut self.queue.stashed_draft_files {
            if item.id == local_id {
                apply(item);
            }
        }
        for failed in &mut self.queue.failed_submissions {
            for item in &mut failed.attachments {
                if item.id == local_id {
                    apply(item);
                }
            }
        }
        in_queue_entries
    }

    pub(in crate::core) fn preuploaded(
        &mut self,
        binding: u64,
        session: String,
        local_id: u64,
        v: Value,
    ) {
        let wrong_sid = v.get("session_id").is_some_and(|id| id != &session);
        if self.binding != binding || self.chat.id != session || !self.in_scope(&v) || wrong_sid {
            self.fail_stale_waiting(local_id);
            return;
        }
        let waiting_here = self
            .files
            .waiting
            .as_ref()
            .is_some_and(|w| w.local_id == local_id);
        let msg = field(&v, "message");
        let redacted = (!msg.is_empty()).then(|| self.redact(msg));
        let mut prepared_any = false;
        let mut failed_notice = None;
        let in_queue = self.update_preupload_matches(local_id, |item| {
            let prepared = parse_prepared_ref(&item.kind, &v);
            let err = match (prepared.is_some(), redacted.as_ref()) {
                (true, _) => {
                    prepared_any = true;
                    None
                }
                (false, None) => Some("invalid gateway receipt".into()),
                (false, Some(text)) => Some(text.clone()),
            };
            if let Some(ref text) = err
                && !waiting_here
                && failed_notice.is_none()
            {
                failed_notice = Some(format!("Could not attach {}: {text}", item.name));
            }
            (item.pre_uploading, item.prepared, item.upload_error) = (false, prepared, err);
        });
        if let Some(notice) = failed_notice {
            self.files.upload_notices.push(notice);
        }
        if in_queue && prepared_any {
            self.flush_ready_local_queue_to_canonical();
        }
        self.resume_waiting_upload(local_id);
    }

    pub(in crate::core) fn preupload_failed(
        &mut self,
        b: u64,
        s: String,
        local_id: u64,
        message: &str,
    ) {
        if self.binding != b || self.chat.id != s {
            self.fail_stale_waiting(local_id);
            return;
        }
        let waiting_here = self
            .files
            .waiting
            .as_ref()
            .is_some_and(|w| w.local_id == local_id);
        let redacted = self.plain_reason(super::Asked::Change, message);
        let mut failed_notice = None;
        self.update_preupload_matches(local_id, |item| {
            if !waiting_here && failed_notice.is_none() {
                failed_notice = Some(format!("Could not attach {}: {redacted}", item.name));
            }
            (item.pre_uploading, item.upload_error) = (false, Some(redacted.clone()));
        });
        if let Some(notice) = failed_notice {
            self.files.upload_notices.push(notice);
        }
        // Retry a refused eager upload, never one whose receipt was lost.
        if waiting_here
            && crate::core::queue::delivery::is_unconfirmed(message)
            && let Some(w) = self.files.waiting.take()
        {
            return self.upload_failure(w.upload, message);
        }
        self.resume_waiting_upload(local_id);
    }
}

impl Local {
    pub(in crate::core) fn receipt(&self, v: &Value) -> Option<PreparedRef> {
        parse_prepared_ref(&self.kind, v)
    }
    /// How the sent message shows this file; `sent` is the gateway's reference to it.
    pub(in crate::core) fn row_media(&self, sent: Option<&String>) -> chat::RowMedia {
        let (kind, src) = match self.kind {
            Kind::Image => {
                let e = self
                    .name
                    .rsplit_once('.')
                    .map(|(_, s)| s.to_ascii_lowercase());
                let mime = match e.as_deref().unwrap_or_default() {
                    "jpg" | "jpeg" => "image/jpeg",
                    "gif" => "image/gif",
                    "webp" => "image/webp",
                    _ => "image/png",
                };
                ("image", format!("data:{mime};base64,{}", self.encoded))
            }
            Kind::Media => (self.kind_str(), self.name.clone()),
            Kind::File => {
                let path = sent.and_then(|r| r.strip_prefix("@file:"));
                (
                    "file",
                    path.map_or(&*self.name, |p| p.trim_matches(['`', '"']))
                        .to_owned(),
                )
            }
        };
        let alt = self.name.clone();
        chat::RowMedia { kind, src, alt }
    }
}

/// The name only: what a file holds never reaches a log.
impl std::fmt::Debug for Local {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Local").field("name", &self.name).finish()
    }
}

#[cfg(test)]
#[path = "attachments_preupload_tests.rs"]
mod preupload_tests;

#[cfg(test)]
impl super::Files {
    pub(in crate::core) fn hold_reading_for_test(
        &mut self,
    ) -> std::sync::mpsc::Sender<Result<Vec<Local>, String>> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.reading = Some(rx);
        tx
    }
}
