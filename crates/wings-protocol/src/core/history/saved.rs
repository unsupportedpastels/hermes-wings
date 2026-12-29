//! The newest messages of chats opened before, kept on disk so a chat opens at once after a
//! restart. They are only a first sight: the gateway is always asked whether they still hold.
//!
//! One file per chat holds the reply its first page came from: `<gateway>/<identity>/<chat>`,
//! all three hashed. The first line has the `ETag` and a checksum, the rest is the reply with
//! everything that looks like a credential taken out.
use super::http;
use crate::api::Connection;
use crate::core::commands::redact;
use crate::core::{Client, field};
use crate::credentials::{
    atomic_write_0600, normalize_base_url, read_regular_in_dir, runtime_headers, runtime_oauth,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

/// Larger replies are not worth keeping: reading them back would not be quick.
const MAX_FILE_BYTES: usize = 1024 * 1024;
const LIMITS: Limits = Limits {
    files: 200,
    bytes: 32 * 1024 * 1024,
    age: Duration::from_secs(30 * 24 * 60 * 60),
};

#[derive(Clone, Copy)]
struct Limits {
    files: usize,
    bytes: u64,
    age: Duration,
}

pub(super) struct SavedReply {
    /// Absent when something was taken out: the gateway is then asked for the whole page.
    pub(super) etag: Option<String>,
    pub(super) body: Vec<u8>,
}

/// Where the reply of one chat is kept, and how many removals came before it was asked for.
#[derive(Clone)]
pub(super) struct Place {
    gateway: PathBuf,
    identity: PathBuf,
    file: String,
    removals: u64,
}

impl Place {
    pub(super) fn path(&self) -> PathBuf {
        self.identity.join(&self.file)
    }
}

pub(in crate::core) struct SavedChats {
    root: PathBuf,
    /// Counted without the lock below, so the main thread never waits for the disk.
    removals: AtomicU64,
    /// Held while files change.
    disk: Mutex<()>,
}

static SAVED: OnceLock<Arc<SavedChats>> = OnceLock::new();
#[cfg(test)]
thread_local! {
    /// Tests share one process: each has its own folder, or none.
    static OWN: std::cell::RefCell<Option<Arc<SavedChats>>> = const { std::cell::RefCell::new(None) };
}

/// Keeps chats under `dir` from now on. Without this call nothing is saved.
pub fn set_saved_chats_dir(dir: Option<PathBuf>) {
    if let Some(dir) = dir {
        let saved = Arc::new(SavedChats::new(dir));
        if SAVED.set(Arc::clone(&saved)).is_ok() {
            std::thread::spawn(move || {
                let _guard = saved.lock();
                saved.prune(LIMITS);
            });
        }
    }
}

/// Drops saved chats of gateways absent from `urls` (removed while closed) and prunes limits.
pub fn reconcile_saved_gateways(urls: Vec<String>) {
    if let Some(saved) = SavedChats::global() {
        std::thread::spawn(move || saved.keep_only_gateways(&urls));
    }
}

/// Removes every saved chat of the gateway at `url`: signed out, or its connection is gone.
pub(crate) fn forget_gateway(url: &str) {
    if let Some(saved) = SavedChats::global() {
        saved.forget_gateway(url);
    }
}

fn saved_at(dir: Option<&Path>) -> Option<Arc<SavedChats>> {
    match dir {
        Some(path) => Some(Arc::new(SavedChats::new(path.to_path_buf()))),
        None => SavedChats::global(),
    }
}

fn library_file(slot: &str) -> String {
    format!("{}.lib", name(&[b"lib", slot.trim().as_bytes()]))
}

/// Reads the saved newest page of `sid` for `a` when present, fresh, and intact.
pub fn load_saved_chat_body(a: &Connection, sid: &str, dir: Option<&Path>) -> Option<Vec<u8>> {
    let saved = saved_at(dir)?;
    let place = saved.place(a, sid)?;
    saved.load(&place).map(|reply| reply.body)
}

/// Reads the saved Library index JSON for `(a, slot)` using the same gateway/identity isolation,
/// checksum, and expiry rules as saved chat pages.
pub fn load_saved_library(a: &Connection, slot: &str, dir: Option<&Path>) -> Option<Vec<u8>> {
    let saved = saved_at(dir)?;
    let place = saved.blob_place(a, &library_file(slot))?;
    saved.load(&place).map(|reply| reply.body)
}

/// Saves the Library index JSON for `(a, slot)` with credential redaction and `0600` atomic write.
pub fn save_saved_library(a: &Connection, slot: &str, body: &[u8], dir: Option<&Path>) {
    if let Some(saved) = saved_at(dir)
        && let Some(place) = saved.blob_place(a, &library_file(slot))
    {
        saved.save(&place, None, body, a);
    }
}

/// Removes the saved Library index for `(a, slot)`.
pub fn forget_saved_library(a: &Connection, slot: &str, dir: Option<&Path>) {
    if let Some(saved) = saved_at(dir)
        && let Some(place) = saved.blob_place(a, &library_file(slot))
    {
        saved.forget(&place);
    }
}

/// Removes all saved data of the gateway at `url` under `dir` (or the global saved-chats folder).
pub fn forget_saved_gateway_in(url: &str, dir: Option<&Path>) {
    if let Some(saved) = saved_at(dir) {
        saved.forget_gateway(url);
    }
}

fn name(parts: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    for part in parts {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h.finalize()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Who is signed in, not with which token: that one is renewed all the time. `None` when the
/// gateway does not say, and then nothing is saved.
fn identity(a: &Connection) -> Option<String> {
    let mut parts: Vec<Vec<u8>> = if a.oauth {
        let who = runtime_oauth(&a.url).filter(|t| !t.user_id.trim().is_empty())?;
        vec![who.provider.into_bytes(), who.user_id.into_bytes()]
    } else {
        let token = Some(a.token.trim()).filter(|t| !t.is_empty())?;
        vec![b"token".to_vec(), token.as_bytes().to_vec()]
    };
    let mut headers = runtime_headers(&a.url);
    headers.sort_unstable();
    parts.extend(headers.into_iter().map(|(k, v)| format!("{k}: {v}").into()));
    let parts: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
    Some(name(&parts))
}

fn chat_file(profile: &str, sid: &str) -> String {
    let profile = profile.trim().to_ascii_lowercase();
    format!(
        "{}.chat",
        name(&[profile.as_bytes(), sid.trim().as_bytes()])
    )
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let dirs = entries.filter(|e| e.file_type().is_ok_and(|t| t.is_dir()));
    dirs.map(|e| e.path()).collect()
}

/// Ensures an existing real directory is owner-only (`0700`) on Unix without following symlinks.
fn tighten_dir(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::symlink_metadata(dir)
            && meta.file_type().is_dir()
            && (meta.permissions().mode() & 0o777) != 0o700
        {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Takes credentials out of every text in `v`. Returns whether there were any.
fn redact_texts(v: &mut Value, a: &Connection) -> bool {
    match v {
        Value::String(s) => {
            let clean = redact::scrub([a], &Client::redact_credential_shapes(s));
            let found = clean != *s;
            *s = clean;
            found
        }
        Value::Array(all) => all.iter_mut().fold(false, |f, v| redact_texts(v, a) | f),
        Value::Object(all) => all.values_mut().fold(false, |f, v| redact_texts(v, a) | f),
        _ => false,
    }
}

/// `body` without credentials, and whether there were any. `None` when it cannot be cleaned.
fn cleaned(body: &[u8], a: &Connection) -> Option<(Vec<u8>, bool)> {
    let mut v: Value = serde_json::from_slice(body).ok()?;
    let found = redact_texts(&mut v, a);
    // Once more as a whole: a name in one text may give away the value in the next.
    let text = v.to_string();
    if !Client::has_credential_shape(&text) {
        return Some((text.into_bytes(), found));
    }
    let text = Client::redact_credential_shapes(&text);
    let clean =
        !Client::has_credential_shape(&text) && serde_json::from_str::<Value>(&text).is_ok();
    clean.then(|| (text.into_bytes(), true))
}

impl SavedChats {
    pub(in crate::core) fn new(root: PathBuf) -> Self {
        Self {
            root,
            removals: AtomicU64::new(0),
            disk: Mutex::new(()),
        }
    }

    pub(super) fn global() -> Option<Arc<Self>> {
        #[cfg(test)]
        if let Some(own) = OWN.with_borrow(Clone::clone) {
            return Some(own);
        }
        SAVED.get().cloned()
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.disk.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A read under way may not bring back what is removed next.
    fn count_removal(&self) {
        self.removals.fetch_add(1, Ordering::SeqCst);
    }

    pub(super) fn place(&self, a: &Connection, sid: &str) -> Option<Place> {
        let base = normalize_base_url(&a.url);
        let gateway = self.root.join(name(&[base.as_bytes()]));
        (!base.is_empty()).then_some(())?;
        Some(Place {
            identity: gateway.join(identity(a)?),
            gateway,
            file: chat_file(&a.profile, sid),
            removals: self.removals.load(Ordering::SeqCst),
        })
    }

    /// Where the chat list of an agent is kept, next to its chats and removed with them.
    pub(super) fn list_place(&self, a: &Connection) -> Option<Place> {
        let profile = a.profile.trim().to_ascii_lowercase();
        let file = format!("{}.list", name(&[profile.as_bytes()]));
        Some(Place {
            file,
            ..self.place(a, "")?
        })
    }

    fn blob_place(&self, a: &Connection, file: &str) -> Option<Place> {
        Some(Place {
            file: file.to_owned(),
            ..self.place(a, "")?
        })
    }

    /// One bounded, atomically published local page for the first frame. Do not
    /// wait behind a writer or prune on the UI thread; the worker can retry.
    pub(super) fn preview(&self, place: &Place) -> Option<SavedReply> {
        let _guard = self.disk.try_lock().ok()?;
        let old = place.path().metadata().ok()?.modified().ok()?;
        if old.elapsed().is_ok_and(|age| age >= LIMITS.age) {
            return None;
        }
        read(place)
    }

    /// The saved reply of a chat. A damaged or outdated file is removed instead.
    pub(super) fn load(&self, place: &Place) -> Option<SavedReply> {
        let _guard = self.lock();
        let path = place.identity.join(&place.file);
        let old = path.metadata().ok()?.modified().ok()?;
        let fresh = old.elapsed().map_or(true, |age| age < LIMITS.age);
        let found = fresh.then(|| read(place)).flatten();
        if found.is_none() {
            let _ = fs::remove_file(path);
        }
        found
    }

    /// Keeps `body` for the next start, unless the chat was removed since `place` was made.
    pub(super) fn save(&self, place: &Place, etag: Option<&str>, body: &[u8], a: &Connection) {
        if body.len() > MAX_FILE_BYTES {
            return self.forget(place);
        }
        let Some((body, changed)) = cleaned(body, a) else {
            return self.forget(place);
        };
        let etag = etag.filter(|_| !changed);
        let head = json!({"v": 1, "etag": etag, "sum": name(&[&body])});
        let mut data = head.to_string().into_bytes();
        data.push(b'\n');
        data.extend(body);
        let _guard = self.lock();
        if self.removals.load(Ordering::SeqCst) != place.removals {
            return;
        }
        // Another account on this gateway is not coming back to its chats here.
        for other in subdirs(&place.gateway) {
            if other != place.identity {
                let _ = fs::remove_dir_all(other);
            }
        }
        tighten_dir(&self.root);
        let _ = atomic_write_0600(&place.identity.join(&place.file), &data);
        tighten_dir(&self.root);
        tighten_dir(&place.gateway);
        tighten_dir(&place.identity);
        self.prune(LIMITS);
    }

    /// The gateway confirmed the saved reply: it is as good as new.
    pub(super) fn touch(&self, place: &Place) {
        let _guard = self.lock();
        let path = place.identity.join(&place.file);
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file()) {
            return;
        }
        let file = fs::File::options().append(true).open(&path);
        let _ = file.and_then(|f| f.set_modified(SystemTime::now()));
    }

    pub(super) fn forget(&self, place: &Place) {
        self.count_removal();
        let _guard = self.lock();
        let _ = fs::remove_file(place.identity.join(&place.file));
    }

    fn forget_gateway(&self, url: &str) {
        self.count_removal();
        let _guard = self.lock();
        let base = normalize_base_url(url);
        let _ = fs::remove_dir_all(self.root.join(name(&[base.as_bytes()])));
    }

    /// Removes the saved copy of a deleted chat, on whichever gateway it was.
    pub(in crate::core) fn forget_chat(self: &Arc<Self>, profile: &str, sid: &str) {
        self.count_removal();
        let (saved, file) = (Arc::clone(self), chat_file(profile, sid));
        std::thread::spawn(move || {
            let _guard = saved.lock();
            for identity in subdirs(&saved.root).iter().flat_map(|gw| subdirs(gw)) {
                let _ = fs::remove_file(identity.join(&file));
            }
        });
    }

    /// Drops saved chats of other accounts on the same gateway as `a`, even before saving again.
    pub(in crate::core) fn sweep_other_identities(self: &Arc<Self>, a: &Connection) {
        let Some(place) = self.place(a, "_") else {
            return;
        };
        let saved = Arc::clone(self);
        std::thread::spawn(move || {
            let _guard = saved.lock();
            for other in subdirs(&place.gateway) {
                if other != place.identity {
                    saved.count_removal();
                    let _ = fs::remove_dir_all(other);
                }
            }
        });
    }

    /// Drops gateway folders not listed in `urls` (connections removed while closed) and prunes.
    pub(in crate::core) fn keep_only_gateways(&self, urls: &[String]) {
        let keep: Vec<String> = urls
            .iter()
            .map(|u| normalize_base_url(u))
            .filter(|b| !b.is_empty())
            .map(|b| name(&[b.as_bytes()]))
            .collect();
        let _guard = self.lock();
        for gw in subdirs(&self.root) {
            let seen = gw
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| keep.iter().any(|k| k == n));
            if !seen {
                self.count_removal();
                let _ = fs::remove_dir_all(gw);
            }
        }
        self.prune(LIMITS);
    }

    /// Drops what is too old, then the longest unused until the rest is within `limits`.
    fn prune(&self, limits: Limits) {
        let mut files = Vec::new();
        for dir in subdirs(&self.root).iter().flat_map(|gw| subdirs(gw)) {
            for file in fs::read_dir(dir).into_iter().flatten().flatten() {
                if let Ok(meta) = file.metadata() {
                    let used = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                    files.push((used, meta.len(), file.path()));
                }
            }
        }
        files.sort_unstable_by(|a, b| b.cmp(a));
        let (mut kept, mut bytes) = (0, 0);
        for (used, len, path) in files {
            let old = used.elapsed().is_ok_and(|age| age > limits.age);
            // Left behind by a write that never finished.
            let partial = path.extension().is_some_and(|e| e == "tmp");
            if old || partial || kept == limits.files || bytes + len > limits.bytes {
                let _ = fs::remove_file(path);
            } else {
                (kept, bytes) = (kept + 1, bytes + len);
            }
        }
        for gw in subdirs(&self.root) {
            for dir in subdirs(&gw) {
                let _ = fs::remove_dir(dir);
            }
            let _ = fs::remove_dir(gw);
        }
    }
}

fn read(place: &Place) -> Option<SavedReply> {
    let max = MAX_FILE_BYTES as u64 + 4_096;
    let data = read_regular_in_dir(&place.identity, &place.file, max).ok()?;
    let at = data.iter().position(|b| *b == b'\n')?;
    let head: Value = serde_json::from_slice(&data[..at]).ok()?;
    let body = data[at + 1..].to_vec();
    (head["v"] == 1 && field(&head, "sum") == name(&[&body])).then(|| SavedReply {
        etag: head["etag"].as_str().map(str::to_owned),
        body,
    })
}

/// The part of one history read that deals with the saved copy.
pub(super) struct Copy {
    saved: Arc<SavedChats>,
    place: Place,
    /// Show the copy while the gateway is asked.
    show: bool,
    pub(super) preview_etag: Option<String>,
}

impl Copy {
    pub(super) fn new(
        saved: Option<Arc<SavedChats>>,
        a: &Connection,
        sid: &str,
        show: bool,
    ) -> Option<Self> {
        let saved = saved?;
        let place = saved.place(a, sid)?;
        Some(Self {
            saved,
            place,
            show,
            preview_etag: None,
        })
    }

    async fn run<R: Send + 'static>(
        &self,
        f: impl FnOnce(&SavedChats, &Place) -> R + Send + 'static,
    ) -> Option<R> {
        let (saved, place) = (Arc::clone(&self.saved), self.place.clone());
        let run = tokio::task::spawn_blocking(move || f(&saved, &place));
        run.await.ok()
    }

    pub(super) async fn load(&self) -> Option<SavedReply> {
        if !self.show {
            return None;
        }
        self.run(SavedChats::load).await.flatten()
    }

    pub(super) async fn exists(&self) -> bool {
        let there = |_: &SavedChats, p: &Place| p.identity.join(&p.file).exists();
        self.run(there).await == Some(true)
    }

    pub(super) fn keep(&self, body: http::Body, a: &Connection) {
        let (saved, place, a) = (Arc::clone(&self.saved), self.place.clone(), a.clone());
        tokio::task::spawn_blocking(move || {
            if body.confirmed {
                saved.touch(&place);
            } else {
                saved.save(&place, body.etag.as_deref(), &body.bytes, &a);
            }
        });
    }

    pub(super) async fn forget(&self) {
        let _ = self.run(SavedChats::forget).await;
    }
}

#[cfg(test)]
#[path = "saved_tests.rs"]
mod tests;
