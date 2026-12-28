use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

use super::file_scope::*;
use super::navigation::{constant_time_eq, scheme_of, strip_capability_param, url_suffix};

/// The private URL scheme local files are served through. WebKit can gate a
/// file request only through a custom scheme handler, so every request
/// (document, subframe, script, image, style, media, fetch/XHR) reaches
/// [`open_preview_response`](super::open_preview_response) and is judged one by one, like Desktop's
/// `onBeforeRequest` file gate (Hermes Desktop (`preview-file-scope.ts:163-172`)).
/// No WebKit file read grant is ever issued. The scheme is internal: the
/// chrome shows the `file:///` URL ([`FileGate::display_url`]).
pub const PREVIEW_SCHEME: &str = "hermes-preview";

/// A `hermes-preview:` URL that names no file the gate knows, as it appears in
/// events and logs: the origin token and the path secret never leave the gate.
pub const REDACTED_PREVIEW_URL: &str = "hermes-preview://redacted/";

/// The per-install key origin tokens are derived from: 32 random bytes kept
/// in `<config>/hermes-wings/browser-origin.key` (mode 0600), created on
/// first use ([`load_or_create_install_key`]). When it cannot be read or
/// written the process uses a random key, so origins (and their
/// `localStorage`) last until the app quits.
fn resolve_install_key(denied: bool, cfg: impl FnOnce() -> Option<PathBuf>) -> [u8; 32] {
    if denied {
        return random_install_key();
    }
    cfg()
        .map(|d| d.join("hermes-wings/browser-origin.key"))
        .and_then(|p| load_or_create_install_key(&p, &random_install_key))
        .unwrap_or_else(random_install_key)
}

fn install_origin_key() -> &'static [u8; 32] {
    static KEY: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    KEY.get_or_init(|| resolve_install_key(crate::real_web_view_denied(), default_config_dir))
}

fn random_install_key() -> [u8; INSTALL_KEY_LEN] {
    let mut k = [0u8; INSTALL_KEY_LEN];
    k[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    k[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    k
}

const INSTALL_KEY_LEN: usize = 32;
const MAX_PIN_ORIGINS: usize = 512;

/// `O_NOFOLLOW | O_NONBLOCK` for `custom_flags` (no `libc` dependency): a
/// symlink is refused at open and a FIFO never blocks the open. `0` on a
/// target whose values are not listed here; the `symlink_metadata` check
/// before the open and the `fstat` check after it still refuse both.
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub const OPEN_NOFOLLOW_NONBLOCK: i32 = 0x0100 | 0x0004;
#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    )
))]
#[doc(hidden)]
pub const OPEN_NOFOLLOW_NONBLOCK: i32 = 0o100000 | 0o4000;
#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "riscv64",
        target_arch = "loongarch64",
        target_arch = "s390x"
    )
))]
#[doc(hidden)]
pub const OPEN_NOFOLLOW_NONBLOCK: i32 = 0o400000 | 0o4000;
#[cfg(not(any(
    target_os = "macos",
    all(
        target_os = "linux",
        any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "riscv64",
            target_arch = "loongarch64",
            target_arch = "s390x"
        )
    )
)))]
#[doc(hidden)]
pub const OPEN_NOFOLLOW_NONBLOCK: i32 = 0;

/// Open options that never follow a final symlink or block on a FIFO; created files get mode 0600.
#[doc(hidden)]
pub fn key_open_options() -> std::fs::OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut opts = std::fs::OpenOptions::new();
        opts.mode(0o600).custom_flags(OPEN_NOFOLLOW_NONBLOCK);
        opts
    }
    #[cfg(not(unix))]
    std::fs::OpenOptions::new()
}

/// Opens `path` read-only without following a final symlink or blocking on a
/// FIFO, verifying that the opened descriptor is a regular file matching the
/// pre-open `symlink_metadata` identity.
pub(super) fn open_regular_nofollow(
    path: &Path,
    before: &std::fs::Metadata,
) -> Option<(std::fs::File, std::fs::Metadata)> {
    if !before.file_type().is_file() {
        return None;
    }
    let file = key_open_options().read(true).open(path).ok()?;
    let opened = file.metadata().ok()?;
    if !opened.file_type().is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.dev() != before.dev() || opened.ino() != before.ino() {
            return None;
        }
    }
    Some((file, opened))
}

fn is_real_dir(dir: &Path) -> bool {
    let norm = dir.components().as_path();
    !norm.as_os_str().is_empty()
        && std::fs::symlink_metadata(norm).is_ok_and(|m| m.file_type().is_dir())
}

fn split_key_path(path: &Path) -> Option<(&Path, PathBuf)> {
    if path
        .as_os_str()
        .as_encoded_bytes()
        .last()
        .is_some_and(|&b| b == b'/' || b == b'\\')
    {
        return None;
    }
    let name = path.file_name()?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())?
        .components()
        .as_path();
    (!parent.as_os_str().is_empty()).then(|| (parent, parent.join(name)))
}

fn target_is_regular_or_missing(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(m) => m.file_type().is_file(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// What the key file holds.
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum InstallKeyFile {
    Valid([u8; INSTALL_KEY_LEN]),
    Missing,
    /// A regular file of the wrong length (empty after a crash, truncated,
    /// overlong): repaired.
    WrongLength,
    /// A symlink, FIFO, device or folder, or unreadable: never followed, read
    /// or replaced.
    Refused,
}

/// Reads the key file without following a symlink or blocking on a FIFO, and
/// reads at most one byte more than a key.
#[doc(hidden)]
pub fn read_install_key_file(path: &Path) -> InstallKeyFile {
    use std::io::Read;
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return InstallKeyFile::Missing,
        Err(_) => return InstallKeyFile::Refused,
        Ok(m) if !m.is_file() => return InstallKeyFile::Refused,
        Ok(_) => {}
    }
    let file = match key_open_options().read(true).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return InstallKeyFile::Missing,
        Err(_) => return InstallKeyFile::Refused,
    };
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return InstallKeyFile::Refused;
    }
    let mut bytes = Vec::with_capacity(INSTALL_KEY_LEN + 1);
    if file
        .take(INSTALL_KEY_LEN as u64 + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return InstallKeyFile::Refused;
    }
    match <[u8; INSTALL_KEY_LEN]>::try_from(bytes.as_slice()) {
        Ok(k) => InstallKeyFile::Valid(k),
        Err(_) => InstallKeyFile::WrongLength,
    }
}

/// Writes `key` to a fresh temp file (0600, `create_new`, no symlink follow)
/// next to the key file and returns its path.
fn write_install_key_temp(dir: &Path, key: &[u8; INSTALL_KEY_LEN]) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let tmp = dir.join(format!(
        ".browser-origin.key.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let mut file = key_open_options().write(true).create_new(true).open(&tmp)?;
    if let Err(e) = file.write_all(key).and_then(|()| file.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(tmp)
}

/// Bounded attempts of [`install_key_step`] (another process may be
/// creating or repairing the file at the same time).
const INSTALL_KEY_ATTEMPTS: usize = 64;

/// One create-or-read pass without the lock. A missing key is created as a
/// temp file hard-linked to the final name, so the file is never seen
/// half-written and creation stays first-writer-wins: a loser re-reads the
/// winner's key. A wrong-length file is replaced atomically (temp + rename),
/// then re-read. `None` when the key cannot be used (refused file, read-only
/// folder): the caller falls back to a per-process key.
#[doc(hidden)]
pub fn install_key_once(
    path: &Path,
    fresh: &dyn Fn() -> [u8; INSTALL_KEY_LEN],
) -> Option<[u8; INSTALL_KEY_LEN]> {
    let (dir, dest) = split_key_path(path)?;
    if !is_real_dir(dir) {
        return None;
    }
    for _ in 0..INSTALL_KEY_ATTEMPTS {
        match read_install_key_file(&dest) {
            InstallKeyFile::Valid(k) => return Some(k),
            InstallKeyFile::Refused => return None,
            InstallKeyFile::Missing => {
                let k = fresh();
                let tmp = write_install_key_temp(dir, &k).ok()?;
                if !is_real_dir(dir) || !target_is_regular_or_missing(&dest) {
                    let _ = std::fs::remove_file(&tmp);
                    return None;
                }
                let linked = std::fs::hard_link(&tmp, &dest);
                let _ = std::fs::remove_file(&tmp);
                match linked {
                    Ok(()) => return Some(k),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(_) => return None,
                }
            }
            InstallKeyFile::WrongLength => {
                let tmp = write_install_key_temp(dir, &fresh()).ok()?;
                if !is_real_dir(dir)
                    || !target_is_regular_or_missing(&dest)
                    || std::fs::rename(&tmp, &dest).is_err()
                {
                    let _ = std::fs::remove_file(&tmp);
                    return None;
                }
            }
        }
    }
    None
}

const INSTALL_LOCK_ATTEMPTS: usize = 200;
const INSTALL_LOCK_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(10);

fn acquire_install_lock<F>(mut try_lock: F, attempts: usize, delay: std::time::Duration) -> bool
where
    F: FnMut() -> Result<(), std::fs::TryLockError>,
{
    for attempt in 0..attempts {
        match try_lock() {
            Ok(()) => return true,
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(e)) if e.kind() == std::io::ErrorKind::Interrupted => {
            }
            Err(_) => return false,
        }
        if attempt + 1 < attempts && !delay.is_zero() {
            std::thread::sleep(delay);
        }
    }
    false
}

/// The install key at `path`: read, created, or repaired. Concurrent first
/// runs (and repairs) agree on one key: they take an advisory lock on
/// `<path>.lock` (opened like the key, never followed or blocked on) for a
/// bounded time, and without the lock [`install_key_once`] still makes
/// creation first-writer-wins.
#[doc(hidden)]
pub fn load_or_create_install_key(
    path: &Path,
    fresh: &dyn Fn() -> [u8; INSTALL_KEY_LEN],
) -> Option<[u8; INSTALL_KEY_LEN]> {
    let (parent, dest) = split_key_path(path)?;
    match std::fs::symlink_metadata(parent) {
        Ok(m) if m.file_type().is_dir() => {}
        Ok(_) => return None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(parent).ok()?;
            if !is_real_dir(parent) {
                return None;
            }
        }
        Err(_) => return None,
    }
    let mut lock_name = dest.as_os_str().to_owned();
    lock_name.push(".lock");
    let lock = key_open_options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(PathBuf::from(lock_name))
        .ok()
        .filter(|f| f.metadata().is_ok_and(|m| m.is_file()));
    let locked = lock.as_ref().is_some_and(|f| {
        acquire_install_lock(
            || f.try_lock(),
            INSTALL_LOCK_ATTEMPTS,
            INSTALL_LOCK_RETRY_DELAY,
        )
    });
    let key = install_key_once(&dest, fresh);
    if locked && let Some(f) = &lock {
        let _ = f.unlock();
    }
    key
}

/// The stable origin token of a pin key: keyed SHA-256 of the per-install key
/// and the canonical key path, 32 lowercase hex characters. The same folder
/// (or shared-folder file) keeps its origin across tabs and launches, so its
/// `localStorage` persists like a `file://` page's does in Desktop's
/// persistent preview partition (Hermes Desktop (`preview-guest-throttle.ts:13`)).
/// Knowing the token is not enough to read anything: every URL also carries
/// the pin's path secret ([`PinOrigin::secret`]).
pub fn origin_token_for_key(key: &Path) -> String {
    let mut h = Sha256::new();
    h.update(b"hermes-wings preview origin\0");
    h.update(install_origin_key());
    h.update(b"\0");
    h.update(key.to_string_lossy().as_bytes());
    h.finalize()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// One pin's origin: `hermes-preview://<token>/<secret>/<absolute path>`
/// serves the pin's files.
///
/// The token is the URL host, so it is the page's web origin, and WebKit tells
/// it to every frame the page embeds (`location.ancestorOrigins`,
/// postMessage `event.origin`). The path secret is never exposed that way: a
/// `hermes-preview:` page sends `Referrer-Policy: no-referrer` on every
/// response so its path (and spent `_hcap`) never leaks in a `Referer` header,
/// and a cross-origin frame cannot read its parent's path. Every request must
/// name both, so a frame that learned the origin still cannot build a URL to
/// the pin's files. Relative links keep the secret; root-relative ones (`/x.js`)
/// lose it and fail, as they point outside the pin on Desktop (`file:///x.js`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinOrigin {
    /// Stable per install and pin key ([`origin_token_for_key`]).
    pub token: String,
    /// Random per pin and per web view (a fresh UUID v4); the first path segment.
    pub secret: String,
    /// [`FilePin::read_access`] of the pin that minted it.
    pub key: PathBuf,
    /// The pin's folder.
    pub root: PathBuf,
}

/// One web view's file gate: the committed document's pin and the scheme
/// origins minted for its pins. The pin moves only on a cross-document commit,
/// never on `history.pushState`.
/// Desktop: `trackPreviewGuest` + `installPreviewFileScope`,
/// Hermes Desktop (`preview-file-scope.ts:117-178`). A Wings web view owns its gate,
/// so a destroyed view takes its pin (and its secrets) with it (`:140-143`).
///
/// Same as Desktop, by design (parent decision, round 3): the verdict is
/// taken on the real path and the file is opened afterwards, so a local
/// process swapping a file for a symlink between the two can win the race
/// (Desktop: verdict, then Hermes Desktop opens the requested path,
/// Hermes Desktop (`preview-file-scope.ts:171`)); a hardlink to a sensitive file under
/// an innocent name is served (a name check cannot see it; Desktop's neither);
/// and on case-insensitive volumes names rely on `canonicalize` returning the
/// on-disk spelling, the property Desktop relies on (`:43-44`).
#[derive(Clone, Debug, Default)]
pub struct FileGate {
    pin: Option<FilePin>,
    /// The origin (token, secret) of the committed `hermes-preview:`
    /// document, set only when that document's own pin is its origin's pin.
    /// Subresources and page-started top-level loads must come from it.
    committed: Option<(String, String)>,
    origins: Vec<PinOrigin>,
}

impl FileGate {
    /// Clears the committed pin and origin (e.g. on WebContent termination, B1).
    pub fn clear_pin(&mut self) {
        self.pin = None;
        self.committed = None;
    }
    /// A cross-document commit of `url` (WebKit `didCommitNavigation`). A
    /// `hermes-preview:` URL is mapped back to its file first.
    pub fn did_navigate(&mut self, url: &str, ctx: &FileScopeContext) {
        if scheme_of(url) == PREVIEW_SCHEME {
            let pin = self.file_url_for(url).and_then(|f| file_pin_for(&f, ctx));
            let origin = self.origin_of_url(url);
            self.committed = match (&pin, origin) {
                (Some(p), Some(o)) if p.read_access() == o.key => {
                    Some((o.token.clone(), o.secret.clone()))
                }
                _ => None,
            };
            self.pin = pin;
        } else {
            self.pin = file_pin_for(url, ctx);
            self.committed = None;
        }
    }
    pub fn pin(&self) -> Option<&FilePin> {
        self.pin.as_ref()
    }
    /// The committed document's origin token, if it is a pinned preview page.
    pub fn committed_token(&self) -> Option<&str> {
        self.committed.as_ref().map(|(t, _)| t.as_str())
    }
    /// Whether `origin` is the committed document's origin (token and secret).
    pub fn is_committed(&self, origin: &PinOrigin) -> bool {
        self.committed.as_ref().is_some_and(|(t, s)| {
            *t == origin.token && constant_time_eq(s.as_bytes(), origin.secret.as_bytes())
        })
    }
    /// The origin a token names in this view. Tokens are stable per pin key,
    /// so this finds the view's origin for that key (its secret included).
    pub fn origin(&self, token: &str) -> Option<&PinOrigin> {
        self.origins.iter().find(|o| o.token == token)
    }
    /// The origin a `hermes-preview:` URL names: its host must be the token
    /// and its first path segment that origin's secret.
    pub fn origin_of_url(&self, url: &str) -> Option<&PinOrigin> {
        if url.trim().len() != url.len() {
            return None;
        }
        let token = preview_token(url)?;
        let parsed = url::Url::parse(url).ok()?;
        // Exact host only: no port, no userinfo (each would mint another web
        // origin for the same pin), checked on the parsed URL and raw authority.
        if parsed.scheme() != PREVIEW_SCHEME
            || parsed.port().is_some()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.host_str() != Some(token)
        {
            return None;
        }
        let secret = parsed.path().strip_prefix('/')?.split('/').next()?;
        if secret.is_empty() {
            return None;
        }
        self.origins
            .iter()
            .find(|o| o.token == token && constant_time_eq(o.secret.as_bytes(), secret.as_bytes()))
    }
    /// The token for `pin`, minting the view's origin for it on first use.
    /// The token is derived from the pin key; the secret is random per view.
    pub fn token_for(&mut self, pin: &FilePin) -> String {
        self.origin_for(pin).token.clone()
    }
    fn origin_for(&mut self, pin: &FilePin) -> &PinOrigin {
        let key = pin.read_access();
        if let Some(i) = self.origins.iter().position(|o| o.key == key) {
            self.origins[i..].rotate_left(1);
            return self.origins.last().expect("non-empty");
        }
        if self.origins.len() >= MAX_PIN_ORIGINS {
            let i = self.origins.iter().position(|o| !self.is_committed(o));
            self.origins.remove(i.unwrap_or(0));
        }
        self.origins.push(PinOrigin {
            token: origin_token_for_key(key),
            secret: uuid::Uuid::new_v4().simple().to_string(),
            key: key.to_path_buf(),
            root: pin.root.clone(),
        });
        self.origins.last().expect("just pushed")
    }
    /// The `hermes-preview:` URL that serves real file (or folder) `real`
    /// under `pin`: `hermes-preview://<token>/<secret>/<absolute path>`, with
    /// a trailing `/` for a folder. `None` outside the pin.
    pub fn preview_url(&mut self, real: &Path, pin: &FilePin) -> Option<String> {
        self.preview_url_with(real, pin, "")
    }
    /// [`Self::preview_url`] followed by a link's `suffix` ([`url_suffix`]); a
    /// suffix that is not a bare `?query` and/or `#fragment` is dropped.
    pub fn preview_url_with(&mut self, real: &Path, pin: &FilePin, suffix: &str) -> Option<String> {
        if real
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        {
            return None;
        }
        real.strip_prefix(&pin.root).ok()?;
        let file_url = if real.is_dir() {
            url::Url::from_directory_path(real)
        } else {
            url::Url::from_file_path(real)
        }
        .ok()?;
        let origin = self.origin_for(pin);
        let suffix =
            if suffix.starts_with(['?', '#']) && url_suffix(&format!("x:{suffix}")) == suffix {
                suffix
            } else {
                ""
            };
        Some(format!(
            "{PREVIEW_SCHEME}://{}/{}{}{suffix}",
            origin.token,
            origin.secret,
            file_url.path()
        ))
    }
    /// The `file:` URL a `hermes-preview:` URL names, or `None` for an unknown
    /// origin or secret, or an encoded `/` (or `\`), which Desktop's
    /// `fileURLToPath` refuses (Hermes Desktop (`hardening.ts:583-622`)). Dot segments
    /// were already folded by URL parsing (above the secret they drop it, and
    /// the URL names nothing); the verdict re-checks the real path.
    pub fn file_url_for(&self, preview_url: &str) -> Option<String> {
        let origin = self.origin_of_url(preview_url)?;
        let url = url::Url::parse(preview_url).ok()?;
        let rest = url.path().strip_prefix(&format!("/{}", origin.secret))?;
        let rest = if rest.is_empty() { "/" } else { rest };
        if !rest.starts_with('/') {
            return None;
        }
        let lower = rest.to_ascii_lowercase();
        if lower.contains("%2f") || lower.contains("%5c") {
            return None;
        }
        Some(format!("file://{rest}"))
    }
    /// What the chrome and every event show for `url`: Desktop's `file:///`
    /// URL for a preview page (with its query and fragment, minus the internal
    /// host capability token), a fixed placeholder for a preview URL that names
    /// nothing (so no token or secret reaches the host's logs), anything else
    /// unchanged.
    pub fn display_url(&self, url: &str) -> String {
        if scheme_of(url) != PREVIEW_SCHEME {
            return url.to_string();
        }
        let Some(file) = self.file_url_for(url) else {
            return REDACTED_PREVIEW_URL.to_string();
        };
        let cleaned = strip_capability_param(url);
        let parsed = url::Url::parse(&cleaned).ok();
        let query = parsed
            .as_ref()
            .and_then(|u| u.query())
            .map(|q| format!("?{q}"))
            .unwrap_or_default();
        let fragment = parsed
            .as_ref()
            .and_then(|u| u.fragment())
            .map(|f| format!("#{f}"))
            .unwrap_or_default();
        format!("{file}{query}{fragment}")
    }
}

/// The token (host) of a `hermes-preview:` URL. `None` when the URL contains
/// ASCII control characters or the authority is more than a bare host.
pub fn preview_token(url: &str) -> Option<&str> {
    if url.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    let rest = url
        .split_once("://")
        .filter(|(s, _)| s.eq_ignore_ascii_case(PREVIEW_SCHEME))?
        .1;
    let host = rest.split(['/', '?', '#']).next()?;
    (!host.is_empty()
        && !host.contains([':', '@', '[', ']', '\\'])
        && !host.bytes().any(|b| b.is_ascii_whitespace()))
    .then_some(host)
}

/// The real file (or, for an approved document, folder) a `hermes-preview:`
/// request may read, or `None` (the page gets a network error). `main_frame`
/// is true only for a main-frame navigation the navigation delegate approved;
/// everything else is a subresource or subframe. Desktop: `previewFileVerdict`
/// (Hermes Desktop (`preview-file-scope.ts:22-41`)) applied per request by
/// `installPreviewFileScope` (`:163-172`):
/// - every request: a known origin and its secret, no encoded `/`, a path
///   that resolves, and no sensitive name under its requested or real path
///   (`:28`, `:53-61`);
/// - a document: its own pin must be the origin's pin; a folder is a document
///   too (Hermes Desktop's directory listing; its pin is the folder, `:110-111`);
/// - anything else: a file, only from the committed document's origin, and
///   inside its pin (or that very file in a shared folder, `:40`).
pub fn preview_request_path(
    url: &str,
    main_frame: bool,
    gate: &FileGate,
    ctx: &FileScopeContext,
) -> Option<PathBuf> {
    let origin = gate.origin_of_url(url)?;
    let file = gate.file_url_for(url)?;
    let real = real_local_path(&file, ctx)?;
    let ft = std::fs::symlink_metadata(&real).ok()?.file_type();
    if main_frame {
        if !(ft.is_file() || ft.is_dir()) {
            return None;
        }
        let pin = file_pin_for(&file, ctx)?;
        let pin_path = pin.file.as_deref().unwrap_or(&pin.root);
        return (pin_path == real && pin.read_access() == origin.key).then_some(real);
    }
    if !ft.is_file() || !gate.is_committed(origin) {
        return None;
    }
    let real_text = real.to_string_lossy().into_owned();
    file_verdict(
        Some(&real_text),
        false,
        gate.pin(),
        PathStyle::native(),
        ctx,
    )
    .then_some(real)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::TryLockError;
    use std::io::{Error, ErrorKind};
    use std::time::Duration;

    #[test]
    fn acquire_install_lock_bails_on_fatal_error_and_retries_transient() {
        use ErrorKind::*;
        fn run(max: usize, mut f: impl FnMut(usize) -> Result<(), TryLockError>) -> (bool, usize) {
            let mut n = 0;
            let ok = acquire_install_lock(
                || {
                    n += 1;
                    f(n)
                },
                max,
                Duration::ZERO,
            );
            (ok, n)
        }
        let err = |k| Err(TryLockError::Error(Error::new(k, "boom")));
        for k in [Unsupported, PermissionDenied, InvalidInput, Other] {
            assert_eq!(run(INSTALL_LOCK_ATTEMPTS, |_| err(k)), (false, 1), "{k:?}");
        }
        let retry = |n| match n {
            1 => Err(TryLockError::WouldBlock),
            2 => err(Interrupted),
            _ => Ok(()),
        };
        assert_eq!(run(5, retry), (true, 3));
        assert_eq!(run(4, |_| Err(TryLockError::WouldBlock)), (false, 4));
        assert_eq!(run(0, |_| Ok(())), (false, 0));
    }

    #[test]
    fn is_committed_and_origin_of_url_check_full_secret() {
        let dir = std::env::temp_dir().join(format!("wings-scheme-ct-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("index.html");
        std::fs::write(&file, b"ok").unwrap();
        let real = std::fs::canonicalize(&file).unwrap();
        let ctx = FileScopeContext {
            cwd: std::fs::canonicalize(&dir).unwrap(),
            ..Default::default()
        };
        let file_url = url::Url::from_file_path(&real).unwrap();
        let pin = file_pin_for(file_url.as_str(), &ctx).unwrap();
        let mut g = FileGate::default();
        let url = g.preview_url(&real, &pin).unwrap();
        g.did_navigate(&url, &ctx);
        let o = g.origin_of_url(&url).unwrap().clone();
        assert!(g.is_committed(&o));
        let (t, s, p) = (&o.token, &o.secret, file_url.path());
        let pre = format!("{PREVIEW_SCHEME}://{t}");
        let pfx = &s[..s.len() - 1];
        let flip = format!("{pfx}{}", if s.ends_with('a') { 'b' } else { 'a' });
        for bad_s in [String::new(), pfx.into(), format!("{s}0"), flip] {
            let mut bad_o = o.clone();
            bad_o.secret = bad_s.clone();
            assert!(
                !g.is_committed(&bad_o) && g.origin_of_url(&format!("{pre}/{bad_s}{p}")).is_none()
            );
        }
        let mut bad_t = o.clone();
        bad_t.token = if t.starts_with('0') { "1" } else { "0" }.repeat(t.len());
        assert!(!g.is_committed(&bad_t));
        for a in ["\\", " x/", "\t/", "/\t"] {
            let u = format!("{pre}{a}{s}{p}");
            assert!(preview_token(&u).is_none() && g.origin_of_url(&u).is_none());
        }
        for b in ["\r\n", "\0", "\x7f"] {
            let u = format!("{pre}/{s}{p}{b}");
            assert!(preview_token(&u).is_none() && g.origin_of_url(&u).is_none());
        }
        assert!(g.origin_of_url(&format!("{url} ")).is_none());
        assert!(g.origin_of_url(&format!(" {url}")).is_none());
        assert_eq!(g.preview_url(&pin.root.join("..").join("x"), &pin), None);
        assert_eq!(preview_request_path(&url, true, &g, &ctx), Some(real));
        let mut tok = |i| {
            let mut ep = pin.clone();
            ep.root = dir.join(format!("p{i}"));
            g.token_for(&ep)
        };
        let first_extra = tok(0);
        for i in 1..MAX_PIN_ORIGINS {
            tok(i);
        }
        assert_eq!(g.origins.len(), MAX_PIN_ORIGINS);
        assert!(g.origin_of_url(&url).is_some() && g.origin(&first_extra).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[cfg(unix)]
    #[test]
    fn install_key_rejects_symlinked_parents_and_open_regular_checks_identity() {
        use std::fs;
        use std::os::unix::fs::symlink;
        let base = std::env::temp_dir().join(format!("wings-key-p-{}", uuid::Uuid::new_v4()));
        let (real, link, dangling) = (base.join("real"), base.join("link"), base.join("dangling"));
        let (missing, reg) = (base.join("missing"), base.join("not-a-dir"));
        let k = "browser-origin.key";
        fs::create_dir_all(&real).unwrap();
        let bt = real.join(k);
        fs::write(&bt, b"short").unwrap();
        symlink(&real, &link).unwrap();
        symlink(&missing, &dangling).unwrap();
        fs::write(&reg, b"x").unwrap();
        let (fresh, ld, oc) = (|| [7u8; 32], load_or_create_install_key, install_key_once);
        for d in [&link, &link.join("."), &dangling, &reg] {
            let p = d.join(k);
            assert!(ld(&p, &fresh).is_none() && oc(&p, &fresh).is_none());
        }
        let tail = PathBuf::from(format!("{}/{k}/", real.display()));
        assert!(ld(&tail, &fresh).is_none() && oc(&tail, &fresh).is_none());
        assert!(!missing.exists() && fs::read(&bt).unwrap() == b"short");
        let kl = real.join("k.link");
        symlink(&bt, &kl).unwrap();
        let t = target_is_regular_or_missing;
        assert!(!t(&kl) && !t(&real) && t(&real.join("absent")) && t(&bt));
        assert!(oc(&kl, &fresh).is_none() && fs::read(&bt).unwrap() == b"short");
        let rm = fs::symlink_metadata(&reg).unwrap();
        let bm = fs::symlink_metadata(&bt).unwrap();
        let o = open_regular_nofollow;
        assert!(o(&reg, &rm).is_some() && o(&reg, &bm).is_none() && o(&kl, &rm).is_none());
        let _ = fs::remove_dir_all(&base);
    }
    #[test]
    fn install_origin_key_skips_disk_when_denied() {
        let absent = std::env::temp_dir().join(format!("wings-kdeny-{}", uuid::Uuid::new_v4()));
        let mut called = false;
        let _ = resolve_install_key(true, || {
            called = true;
            Some(absent.clone())
        });
        assert!(crate::real_web_view_denied() && !called && !absent.exists());
        assert_eq!(install_origin_key(), install_origin_key());
    }
}
