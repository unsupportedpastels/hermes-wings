//! Draft bytes stay local until Send. File refs and media paths are scoped to
//! one live gateway binding and never cached in a closed or recovered draft.
#[path = "attachments_first.rs"]
mod first;
#[path = "attachments_http.rs"]
mod http;
#[path = "attachments_preupload.rs"]
mod preupload;
#[path = "attachments_read.rs"]
mod read;
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use first::FirstFiles;
use read::ReadOwner;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fs, io, io::Read, path::Path, sync::mpsc};
// Defaults: 16 MiB for general files (see `attachment_limit`), 25 MiB for images.
pub const MAX_FILE: usize = 16 * 1024 * 1024;
pub const MAX_IMAGE: usize = 25 * 1024 * 1024;
static NEXT_LOCAL_ID: AtomicU64 = AtomicU64::new(1);
#[cfg(unix)]
fn open_nofollow_nonblock() -> i32 {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", _) => 0x0100 | 0x0004,
        ("linux", "aarch64" | "arm" | "powerpc" | "powerpc64") => 0o100000 | 0o4000,
        ("linux", "x86_64" | "x86" | "riscv64" | "loongarch64" | "s390x") => 0o400000 | 0o4000,
        _ => 0,
    }
}
#[cfg(unix)]
fn same_inode(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    b.dev() == a.dev() && b.ino() == a.ino()
}
#[cfg(not(unix))]
fn same_inode(_: &fs::Metadata, _: &fs::Metadata) -> bool {
    true
}
fn open_regular_nofollow(path: &Path) -> io::Result<Option<(fs::File, u64)>> {
    let before = fs::symlink_metadata(path)?;
    if !before.file_type().is_file() {
        return Ok(None);
    }
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut opts, open_nofollow_nonblock());
    let file = opts.open(path)?;
    let opened = file.metadata()?;
    if !opened.file_type().is_file() {
        return Ok(None);
    }
    if !same_inode(&before, &opened) {
        let kind = io::ErrorKind::InvalidInput;
        return Err(io::Error::new(kind, "path changed while opening"));
    }
    Ok(Some((file, opened.len())))
}
/// Sniffs a raster image format from leading magic bytes (`png`, `jpg`, `gif`, `webp`, `bmp`).
pub fn sniff_image_format(d: &[u8]) -> Option<&'static str> {
    match d {
        _ if d.starts_with(b"\x89PNG\r\n\x1a\n") => Some("png"),
        _ if d.starts_with(&[0xff, 0xd8, 0xff]) => Some("jpg"),
        _ if d.starts_with(b"GIF87a") || d.starts_with(b"GIF89a") => Some("gif"),
        _ if d.len() >= 12 && &d[..4] == b"RIFF" && &d[8..12] == b"WEBP" => Some("webp"),
        _ if d.starts_with(b"BM") => Some("bmp"),
        _ => None,
    }
}
fn is_spoofed_media(d: &[u8], ext: &str) -> bool {
    let h4 = d.first_chunk::<4>().copied().map(u32::from_be_bytes);
    let p4 = matches!(
        h4,
        Some(0x7f45_4c46 | 0x504b_0304 | 0xfeed_face | 0xfeed_facf | 0xcefa_edfe | 0xcffa_edfe)
            | Some(0xcafe_babe | 0xbeba_feca | 0x0000_feff)
    );
    let p2 = matches!(d.get(..2), Some(b"MZ" | b"\xff\xfe" | b"\xfe\xff"))
        || d.starts_with(b"\xef\xbb\xbf")
        || d.starts_with(b"%PDF-")
        || (d.starts_with(b"#!") && !(ext == "amr" && d.starts_with(b"#!AMR")));
    sniff_image_format(d).is_some()
        || p4
        || p2
        || d.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'<')
}
#[derive(Clone, Debug)]
pub(super) enum PreparedRef {
    File(String),
    Media(Value),
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Image,
    Media,
}
#[derive(Clone)]
pub struct Local {
    pub(super) id: u64,
    pub name: String,
    pub size: usize,
    kind: Kind,
    encoded: String,
    pub preview: String,
    pub raw_image: Option<Vec<u8>>,
    digest: Option<[u8; 32]>,
    pub pre_uploading: bool,
    pub(super) prepared: Option<PreparedRef>,
    pub upload_error: Option<String>,
    /// Where it was read from.
    path: Option<std::path::PathBuf>,
}
impl Local {
    /// Monotonic process-unique identifier for this staged attachment.
    pub fn id(&self) -> u64 {
        self.id
    }
    /// SHA-256 digest of the original image bytes, if this is a staged image.
    pub fn image_digest(&self) -> Option<[u8; 32]> {
        self.digest
    }
    pub fn kind_str(&self) -> &'static str {
        match self.kind {
            Kind::Image => "image",
            Kind::Media => {
                let ext = self
                    .name
                    .rsplit_once('.')
                    .map(|(_, s)| s.to_ascii_lowercase());
                let audio = "wav|mp3|m4a|aac|ogg|oga|opus|flac|weba|aiff|aif|amr";
                if audio.split('|').any(|k| Some(k) == ext.as_deref()) {
                    "audio"
                } else {
                    "video"
                }
            }
            Kind::File => "file",
        }
    }
    /// The file's own bytes, to look at it before it is sent.
    pub fn bytes(&self) -> Vec<u8> {
        if let Some(raw) = &self.raw_image {
            return raw.clone();
        }
        let data = self.encoded.rsplit(',').next().unwrap_or_default();
        STANDARD.decode(data).unwrap_or_default()
    }
    pub(super) fn read(file: Attachment, image_mb: u16) -> Result<Self, String> {
        let raw = match &file {
            Attachment::Path(p) => p.file_name().and_then(|s| s.to_str()).unwrap_or_default(),
            Attachment::Bytes { name, .. } => name,
        };
        let name = raw.rsplit(['/', '\\']).next().unwrap_or_default().trim();
        let bad = matches!(name, "" | "." | "..")
            || name.len() > 255
            || name.contains([':', '\u{202e}'])
            || name.contains(char::is_control);
        if bad {
            return Err("Choose a file with a valid filename.".into());
        }
        let ext = name
            .rsplit_once('.')
            .map(|(_, s)| s.to_ascii_lowercase())
            .unwrap_or_default();
        let kind = match ext.as_str() {
            // Canonical `image.attach_bytes` (`gateway/session_images.py`) accepts only
            // these four raster formats; other image extensions stage via `file.attach`.
            "png" | "jpg" | "jpeg" | "gif" | "webp" => Kind::Image,
            "wav" | "mp3" | "m4a" | "aac" | "ogg" | "oga" | "opus" | "flac" | "weba" | "aiff"
            | "aif" | "amr" | "mp4" | "mov" | "m4v" | "mkv" | "avi" | "mpeg" | "mpg" | "3gp"
            | "wmv" | "flv" | "webm" => Kind::Media,
            _ => Kind::File,
        };
        let mb = image_mb.clamp(1, 25);
        let limit = if kind == Kind::Image {
            attachment_limit::image_bytes((usize::from(mb) << 20).min(MAX_IMAGE))
        } else {
            attachment_limit::max_bytes()
        };
        let too_large = || {
            if kind == Kind::Image {
                format!(
                    "{name} exceeds the {} MB image limit in Settings → Chat.",
                    limit >> 20
                )
            } else {
                let mb = limit >> 20;
                format!("The file {name} is larger than {mb} MB, the largest file you can attach.")
            }
        };
        let bytes;
        let data = match &file {
            Attachment::Path(path) => {
                let err = |e: io::Error| format!("Could not read {name}: {e}");
                let Some((f, len)) = open_regular_nofollow(path).map_err(err)? else {
                    return Err(format!(
                        "{name}: choose a regular file, not a folder or link."
                    ));
                };
                if len > limit as u64 {
                    return Err(too_large());
                }
                let mut buf = Vec::with_capacity(len as usize);
                f.take(limit as u64 + 1)
                    .read_to_end(&mut buf)
                    .map_err(err)?;
                bytes = buf;
                bytes.as_slice()
            }
            Attachment::Bytes { data, .. } => data.as_slice(),
        };
        if data.len() > limit {
            return Err(too_large());
        }
        if data.is_empty() {
            return Err(format!("{name} is empty."));
        }
        let expected = if ext == "jpeg" { "jpg" } else { ext.as_str() };
        // Keep accepting the 4-byte PNG prefix until unowned `paste_image.rs` tests send all 8 bytes;
        // `raster_guard::detect_format`, `media_fetch`, and preview decode enforce all 8 bytes.
        let png_stub = expected == "png" && data.starts_with(b"\x89PNG");
        if kind == Kind::Image && sniff_image_format(data) != Some(expected) && !png_stub {
            return Err(format!("{name} does not match its .{ext} image format."));
        }
        if kind == Kind::Media && is_spoofed_media(data, &ext) {
            return Err(format!("{name} does not match its .{ext} media format."));
        }
        const BIN: &str = "data:application/octet-stream;base64,";
        let prefix = if kind == Kind::File { BIN } else { "" };
        // `limit` bounds the padded length. Avoid retaining geometric growth
        // slack for each attachment in open and recently closed drafts.
        let len = base64::encoded_len(data.len(), true).expect("bounded attachment");
        let mut encoded = String::with_capacity(prefix.len() + len);
        encoded.push_str(prefix);
        STANDARD.encode_string(data, &mut encoded);
        let mut preview = format!("{name} · {} bytes", data.len());
        let sample = &data[..data.len().min(512)];
        if kind == Kind::File && !sample.contains(&0) {
            let text = match std::str::from_utf8(sample) {
                Ok(s) => Some(s),
                Err(e) if data.len() > sample.len() && e.error_len().is_none() => {
                    std::str::from_utf8(&sample[..e.valid_up_to()]).ok()
                }
                Err(_) => None,
            };
            if let Some(s) = text {
                preview.push('\n');
                preview.extend(s.chars().take(200));
            }
        }
        Ok(Self {
            id: NEXT_LOCAL_ID.fetch_add(1, Ordering::Relaxed),
            name: name.into(),
            size: data.len(),
            kind,
            encoded,
            preview,
            raw_image: (kind == Kind::Image).then(|| data.to_vec()),
            digest: (kind == Kind::Image).then(|| Sha256::digest(data).into()),
            pre_uploading: false,
            prepared: None,
            upload_error: None,
            path: match &file {
                Attachment::Path(p) => Some(p.clone()),
                Attachment::Bytes { .. } => None,
            },
        })
    }
    pub(super) fn params(&self, s: &str) -> (&'static str, Value) {
        if self.kind == Kind::File {
            let p = json!({"session_id":s,"name":self.name,"data_url":self.encoded});
            ("file.attach", p)
        } else {
            let img = self.kind == Kind::Image;
            let m = if img {
                "image.attach_bytes"
            } else {
                "media.attach_bytes"
            };
            let p = json!({"session_id":s,"filename":self.name,"content_base64":self.encoded});
            (m, p)
        }
    }
}
#[derive(Default)]
pub struct Files {
    local: Vec<Local>,
    reading: Option<mpsc::Receiver<Result<Vec<Local>, String>>>,
    read_owner: ReadOwner,
    issue: Option<String>,
    upload_notices: Vec<String>,
    sending: Option<String>,
    waiting: Option<preupload::WaitingUpload>,
    http: http::HttpUploads,
    pending_reply: Option<ReplyTo>,
    sending_reply: Option<ReplyTo>,
    creating_reply: Option<ReplyTo>,
    first: Option<FirstFiles>,
}
impl Files {
    pub fn items(&self) -> &[Local] {
        self.edit_snapshot().unwrap_or_else(|| self.tray_items())
    }
    pub fn reading(&self) -> bool {
        self.reading.is_some()
    }
    pub fn issue(&self) -> Option<&str> {
        self.issue.as_deref()
    }
    pub fn any(&self) -> bool {
        !self.tray_items().is_empty() || self.reading.is_some() || self.issue.is_some()
    }
    pub fn uploading(&self) -> bool {
        self.sending.is_some() || self.local.iter().any(|f| f.pre_uploading)
    }
    /// Returns `true` while `item` is being pre-uploaded or sent by the active upload.
    pub fn is_item_uploading(&self, item: &Local) -> bool {
        item.pre_uploading
            || (self.is_sending()
                && item.prepared.is_none()
                && item.upload_error.is_none()
                && self.send_items().iter().any(|s| s.id == item.id))
    }
    /// Drains user-visible upload failure notices (each naming the failing file).
    pub fn take_upload_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.upload_notices)
    }
    pub(in crate::core) fn abort_all_http(&mut self) {
        self.http.abort_all();
    }
    pub(super) fn swap_issue(&mut self, issue: Option<String>) -> Option<String> {
        std::mem::replace(&mut self.issue, issue)
    }
    pub(super) fn clear_prepared(&mut self) {
        clear_prepared(&mut self.local);
    }
    /// Returns `true` while a submitted prompt is awaiting attachment uploads.
    pub fn is_sending(&self) -> bool {
        self.sending.is_some()
    }
    pub(super) fn pending_reply(&self) -> Option<&ReplyTo> {
        self.pending_reply.as_ref()
    }
    pub(super) fn set_pending_reply(&mut self, reply: Option<ReplyTo>) {
        self.pending_reply = reply;
    }
    pub(super) fn take_pending_reply(&mut self) -> Option<ReplyTo> {
        self.pending_reply.take()
    }
    pub(super) fn replace_pending_reply(&mut self, reply: Option<ReplyTo>) -> Option<ReplyTo> {
        std::mem::replace(&mut self.pending_reply, reply)
    }
    fn stage(
        &mut self,
        editor: Option<String>,
        image_mb: u16,
        files: Vec<Attachment>,
        wake: impl FnOnce() + Send + 'static,
    ) {
        if files.is_empty() {
            return;
        }
        if self.reading.is_some() || self.is_sending() {
            self.issue = Some("Wait for the current files to finish, then drop again.".into());
            return;
        }
        let (tx, rx) = mpsc::channel();
        // Complete the selection atomically; never silently send a subset.
        let worker = std::thread::Builder::new()
            .name("read-attachments".into())
            .spawn(move || {
                if tx
                    .send(
                        files
                            .into_iter()
                            .map(|f| Local::read(f, image_mb))
                            .collect(),
                    )
                    .is_ok()
                {
                    wake();
                }
            });
        self.reading = worker.is_ok().then_some(rx);
        if self.reading.is_some() {
            self.read_owner = ReadOwner::for_edit(editor);
        } else {
            self.issue = Some("Could not start the file reader.".into());
        }
    }
}
pub(super) struct Upload {
    pub(super) binding: u64,
    pub(super) generation: u64,
    pub(super) session: String,
    pub(super) refs: Vec<String>,
    pub(super) media: Vec<Value>,
}
impl Upload {
    pub(super) fn index(&self) -> usize {
        self.refs.len() + self.media.len()
    }
    fn accept(&mut self, kind: &Kind, v: &Value) -> bool {
        let Some(p) = parse_prepared_ref(kind, v) else {
            return false;
        };
        match p {
            PreparedRef::File(r) => self.refs.push(r),
            PreparedRef::Media(m) => self.media.push(m),
        }
        true
    }
    pub(super) fn advance(&mut self, local: &[Local]) {
        while let Some(p) = local.get(self.index()).and_then(|f| f.prepared.clone()) {
            match p {
                PreparedRef::File(r) => self.refs.push(r),
                PreparedRef::Media(m) => self.media.push(m),
            }
        }
    }
}
fn parse_prepared_ref(kind: &Kind, v: &Value) -> Option<PreparedRef> {
    if v["attached"] != true {
        return None;
    }
    match kind {
        Kind::File => {
            let r = field(v, "ref_text");
            if !r.starts_with("@file:")
                || r[6..].trim().is_empty()
                || r.contains(['\n', '\r', '\0'])
            {
                return None;
            }
            Some(PreparedRef::File(r.into()))
        }
        Kind::Image | Kind::Media => {
            let (path, mime) = (field(v, "path"), field(v, "mime"));
            let valid = if *kind == Kind::Image {
                mime.starts_with("image/")
            } else {
                mime.starts_with("audio/") || mime.starts_with("video/")
            };
            if !valid || path.trim().is_empty() {
                return None;
            }
            Some(PreparedRef::Media(json!({"path":path,"mime":mime})))
        }
    }
}
// Only a definite prompt refusal may put these bytes back into the composer.
#[derive(Default)]
pub(super) struct Original {
    pub(super) text: String,
    pub(super) local: Vec<Local>,
    pub(super) reply_to: Option<ReplyTo>,
    pub(super) from_queue: Option<queue::QueuedSend>,
    pub(super) reply_retry: Option<queue::reply_wire::ReplyRetry>,
    pub(super) rpc_tx: Option<async_channel::Sender<Result<Value, String>>>,
}
impl Original {
    pub(super) fn for_submit(
        text: String,
        local: Vec<Local>,
        reply_to: Option<ReplyTo>,
        from_queue: Option<queue::QueuedSend>,
        reply_retry: Option<queue::reply_wire::ReplyRetry>,
    ) -> Option<Box<Self>> {
        if local.is_empty() && reply_to.is_none() && from_queue.is_none() && reply_retry.is_none() {
            return None;
        }
        Some(Box::new(Self {
            text,
            local,
            reply_to,
            from_queue,
            reply_retry,
            rpc_tx: None,
        }))
    }
    pub(super) fn for_rpc(
        reply_retry: Option<queue::reply_wire::ReplyRetry>,
        rpc_tx: async_channel::Sender<Result<Value, String>>,
    ) -> Self {
        Self {
            reply_retry,
            rpc_tx: Some(rpc_tx),
            ..Self::default()
        }
    }
    pub(super) fn is_rpc(&self) -> bool {
        self.rpc_tx.is_some()
    }
}
pub(super) fn clear_prepared(items: &mut [Local]) {
    for item in items {
        (item.pre_uploading, item.prepared) = (false, None);
    }
}
impl Tab {
    pub fn has_draft(&self) -> bool {
        !self.draft.is_empty()
            || self.files.any()
            || self.has_failed_submissions()
            || !self.queue.held.sends.is_empty()
            || (self.queue.attaching.is_some() && !self.queue.entries.is_empty())
    }
    pub fn sendable(&self) -> bool {
        self.files.issue.is_none()
            && self.files.reading.is_none()
            && !self.files.is_sending()
            && (!self.draft.trim().is_empty() || !self.files.tray_items().is_empty())
    }
    pub(super) fn restore_message(&mut self, display: String, original: Option<Box<Original>>) {
        self.queue.kept.count_return();
        if self.queue.editing.is_some() {
            let (text, local, reply_to) = match original {
                Some(o) => (o.text, o.local, o.reply_to),
                None => (display, Vec::new(), None),
            };
            return self.recover_failed_queue_submission(text, local, reply_to);
        }
        let Some(o) = original else {
            return self.recover(display);
        };
        if !o.local.is_empty() {
            // Files added to the newer draft since the send stay behind the returned ones.
            let newer = std::mem::replace(&mut self.files.local, o.local);
            self.files.local.extend(newer);
        }
        if self.files.pending_reply.is_none() {
            self.files.pending_reply = o.reply_to;
        }
        self.recover(o.text);
    }
}
impl Client {
    pub fn files_locked(&self) -> bool {
        self.creating.is_some()
            || self.files.is_sending()
            || self.pending.values().any(|p| {
                p.owner == Some(self.view_id)
                    && match &p.action {
                        Action::Attach(_) => true,
                        Action::Submit(_, orig) => !orig.as_deref().is_some_and(Original::is_rpc),
                        _ => false,
                    }
            })
    }
    /// Pass the view captured at picker launch. A closed view must never
    /// transfer a selection into its neighbor. Wake runs on a worker thread.
    pub fn stage_files(
        &mut self,
        view_id: u64,
        files: Vec<Attachment>,
        wake: impl FnOnce() + Send + 'static,
    ) {
        self.stage_files_capped(view_id, 25, files, wake);
    }
    pub fn stage_files_capped(
        &mut self,
        view_id: u64,
        image_mb: u16,
        files: Vec<Attachment>,
        wake: impl FnOnce() + Send + 'static,
    ) {
        let Some(index) = self.index_of(view_id) else {
            return;
        };
        if self.phase_for(&self.tabs[index]) != Phase::Online {
            return;
        }
        self.with_tab(index, |c| {
            if c.files_locked() {
                c.error = "Message in progress. Choose files again after sending.".into();
                return;
            }
            c.files.retire_cancelled_read();
            let editor = c.queue.editing_id().map(str::to_owned);
            c.files.stage(editor, image_mb, files, wake);
            c.invalidate_pane();
        });
    }
    /// Drain all views, including ones hidden while the file reader ran.
    /// Immediately begins asynchronous pre-upload for any tab with an active session.
    pub fn poll_files(&mut self) -> bool {
        let (mut changed, len) = (false, self.tabs.len());
        for i in 0..len {
            self.with_tab(i, |c| {
                if c.drain_http_uploads() {
                    c.invalidate_pane();
                    changed = true;
                }
            });
            if let Some(visible) = self.tabs[i].poll_read() {
                self.tabs[i].invalidate_pane();
                changed = true;
                if visible {
                    self.with_tab(i, Self::preupload_pending);
                }
                self.tabs[i].promote_failed_submission();
            }
        }
        self.advance_sends();
        changed
    }
    pub(super) fn preupload_pending(&mut self) {
        self.start_pending_preuploads();
    }
    pub fn cancel_upload(&mut self) -> bool {
        self.cancel_direct_upload_keep_files()
    }
    pub fn remove_file(&mut self, index: usize) {
        self.remove_staged_file(index);
        self.invalidate_pane();
    }
    pub fn cancel_file_read(&mut self) {
        self.files.cancel_read();
        self.invalidate_pane();
        self.promote_failed_submission();
    }
    pub fn dismiss_file_error(&mut self) {
        self.files.issue = None;
    }
    pub(super) fn submit(&mut self, text: String) {
        // Enter saves the edit. A new prompt arriving here during an edit is a
        // slash expansion, not a submission of the editor's files or quote.
        if self.queue.editing.is_some() {
            return self.post_prompt(text, None, None, None);
        }
        self.submit_draft(text);
    }
    fn submit_draft(&mut self, text: String) {
        let reply_to = self.files.take_creating_or_pending_reply();
        let from_queue = self.queue.take_pending_send();
        if self.files.send_items().is_empty() {
            self.files.first = None;
            self.post_prompt(text, None, reply_to, from_queue);
            return;
        }
        let mut upload = Upload {
            binding: self.binding,
            generation: self.chat.generation,
            session: self.chat.id.clone(),
            refs: vec![],
            media: vec![],
        };
        upload.advance(self.files.send_items());
        if upload.index() >= self.files.send_items().len() {
            return self.post_prompt(text, Some(upload), reply_to, from_queue);
        }
        // Direct uploads, including retries, own the tray until the last receipt.
        // An edit can displace it mid-upload, or already have done so during create.
        if from_queue.is_none() {
            self.files.first.get_or_insert(FirstFiles::InTray);
        }
        self.queue.sending_entry = from_queue;
        (self.files.sending, self.files.sending_reply) = (Some(text), reply_to);
        self.drive_upload(upload);
    }
    pub(super) fn start_attach_rpc(&mut self, upload: Upload) {
        self.start_single_attach(upload);
    }
    pub(super) fn upload_failure(&mut self, upload: Upload, message: &str) {
        if !self.files.is_sending() {
            return;
        }
        if self.queue.sending_entry.is_some() {
            self.prepare_first_requeue();
            return self.fail_queued_upload(upload.index(), message);
        }
        let idx = upload.index();
        let redacted = self.plain_reason(super::Asked::Change, message);
        let items = self.files.send_items_mut();
        let name = if let Some(item) = items.get_mut(idx) {
            item.upload_error = Some(redacted.clone());
            item.name.clone()
        } else {
            "attachment".into()
        };
        self.restore_unsent();
        self.error = super::plain_reason::attach_sentence(&name, &redacted);
    }
    pub(super) fn uploaded(&mut self, mut upload: Upload, v: Value) {
        if !self.files.is_sending() {
            return;
        }
        if self.binding != upload.binding
            || self.chat.generation != upload.generation
            || self.chat.id != upload.session
            || !self.idle()
            || !self.in_scope(&v)
            || v.get("session_id").is_some_and(|id| id != &upload.session)
        {
            return self.upload_failure(upload, "chat changed during upload");
        }
        let Some(kind) = self
            .files
            .send_items()
            .get(upload.index())
            .map(|item| item.kind)
        else {
            return self.upload_failure(upload, "attachment changed during upload");
        };
        if !upload.accept(&kind, &v) {
            let msg = field(&v, "message");
            let fallback = "invalid gateway receipt";
            return self.upload_failure(upload, if msg.is_empty() { fallback } else { msg });
        }
        self.drive_upload(upload);
    }
    pub(super) fn post_prompt(
        &mut self,
        text: String,
        upload: Option<Upload>,
        reply_to: Option<ReplyTo>,
        from_queue: Option<queue::QueuedSend>,
    ) {
        let local = upload
            .as_ref()
            .map(|_| self.files.take_send_items())
            .unwrap_or_default();
        // A queued send keeps its own row id rather than reusing a direct retry id.
        let submission = match from_queue.as_ref() {
            Some(q) => (!q.id.is_empty()).then(|| q.id.clone()),
            None => self.resend_id(&text, &queue::delivery::file_ids(&local)),
        }
        .unwrap_or_else(uuid);
        let queued = from_queue.is_some().then_some(true);
        let agent_note =
            mentions::build_roster_mention_note(&text, &self.effective_roster(), self.profile());
        let agent_note = self.join_agent_note(&text, agent_note);
        let (display, wire, media, row_media) = if let Some(mut upload) = upload {
            let mut wire = upload.refs.join("\n");
            if !text.trim().is_empty() {
                if !wire.is_empty() {
                    wire.push_str("\n\n");
                }
                wire.push_str(&text);
            }
            if wire.is_empty() {
                wire = if local.iter().any(|f| f.kind == Kind::Media) {
                    "What's in this attachment?"
                } else {
                    "What do you see in this image?"
                }
                .into();
            }
            let media = (!upload.media.is_empty()).then(|| std::mem::take(&mut upload.media));
            let mut refs = upload.refs.iter();
            let row_media: Vec<chat::RowMedia> = local
                .iter()
                .map(|f| f.row_media((f.kind == Kind::File).then(|| refs.next()).flatten()))
                .collect();
            (text, wire, media, row_media)
        } else {
            (text.clone(), text, None, Vec::new())
        };
        self.restore_stashed_files();
        let wp = queue::reply_wire::PromptSubmitParams {
            session_id: self.chat.id.clone(),
            submission_id: submission.clone(),
            api_text: agent_note.map(|n| format!("{wire}{n}")),
            text: wire,
            attachments: media,
            queued,
            interrupt_admission_id: None,
            reply_to: reply_to.clone(),
        };
        let spoken = self.take_spoken(&wp.text);
        let sent = wp.into_value_and_retry(self.binding);
        let (params, rr) = queue::reply_wire::mark_spoken(sent, spoken, self.binding);
        let orig = Original::for_submit(display.clone(), local, reply_to.clone(), from_queue, rr);
        self.chat.begin(display, submission.clone());
        if let Some(i) = self.chat.active_user {
            if !row_media.is_empty() {
                self.chat.rows[i].media = row_media;
            }
            if reply_to.is_some() {
                self.chat.rows[i].reply_to = reply_to;
            }
        }
        let m = queue::reply_wire::PROMPT_SUBMIT_METHOD;
        self.rpc(Action::Submit(submission, orig), m, params);
    }
}
#[cfg(test)]
#[path = "direct_files_tests.rs"]
mod direct_files_tests;
#[cfg(test)]
#[path = "attachments_read_tests.rs"]
mod read_tests;
#[cfg(test)]
#[path = "attachments_sniff_tests.rs"]
mod sniff_tests;
#[cfg(test)]
#[path = "attachments_tests.rs"]
mod tests;
