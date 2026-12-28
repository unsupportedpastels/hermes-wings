use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

// ---------------------------------------------------------------------------
// Local files
// ---------------------------------------------------------------------------

const SAFE_ENV_SUFFIXES: [&str; 4] = ["dist", "example", "sample", "template"];
const SENSITIVE_EXTENSIONS: [&str; 4] = [".kdbx", ".p12", ".pem", ".pfx"];
/// Desktop: `HERMES_CREDENTIAL_FILES`, Hermes Desktop (`hardening.ts:40-55`).
const HERMES_CREDENTIAL_FILES: [&str; 14] = [
    ".env",
    "auth.json",
    "auth.lock",
    ".anthropic_oauth.json",
    "webhook_subscriptions.json",
    "auth/google_oauth.json",
    "bws_cache.json",
    "bws_cache.enc.json",
    "op_cache.json",
    "photon-sidecar.json",
    "cache/bws_cache.json",
    "cache/bws_cache.enc.json",
    "cache/op_cache.json",
    "runtime/photon-sidecar.json",
];
/// Desktop: `HERMES_CREDENTIAL_DIRS`, Hermes Desktop (`hardening.ts:57`).
const HERMES_CREDENTIAL_DIRS: [&str; 4] = ["mcp-tokens", "browser-profile", "vault", "webapp"];

/// The folders the file rules need. Desktop reads these from process state
/// (`os.homedir()`, `os.tmpdir()`, `process.cwd()`, `setSensitiveHermesHome`);
/// Wings passes them in so tests can set them.
#[derive(Clone, Debug, Default)]
pub struct FileScopeContext {
    /// Registered Hermes homes, given spelling and realpath
    /// (`setSensitiveHermesHome`, Hermes Desktop (`hardening.ts:330-348`)).
    pub hermes_homes: Vec<PathBuf>,
    /// `None` (or empty) names no shared folder (Hermes Desktop (`preview-file-scope.ts:87-100`)).
    pub home_dir: Option<PathBuf>,
    pub temp_dirs: Vec<PathBuf>,
    /// Relative request paths and relative folders resolve against this.
    pub cwd: PathBuf,
}

fn is_parent_dir(c: &Component<'_>) -> bool {
    matches!(c, Component::ParentDir) || matches!(c, Component::Normal(s) if *s == "..")
}

fn has_parent_dir_component(path: &Path) -> bool {
    // On Windows verbatim (`\\?\`) paths, `Path::components()` yields `..` as
    // `Component::Normal("..")` and does not split on `/`.
    path.components().any(|c| is_parent_dir(&c))
        || (cfg!(windows)
            && path
                .as_os_str()
                .as_encoded_bytes()
                .split(|&b| matches!(b, b'/' | b'\\'))
                .any(|seg| seg == b".."))
}

fn validate_env_dir(raw: Option<&OsStr>) -> Option<PathBuf> {
    let raw = raw.filter(|v| !v.is_empty())?;
    let path = PathBuf::from(raw);
    if !path.is_absolute() || has_parent_dir_component(&path) {
        return None;
    }
    Some(path)
}

#[cfg(unix)]
fn unix_home_dir_with(get_var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    validate_env_dir(get_var("HOME").as_deref())
}

#[cfg(unix)]
fn unix_config_dir_with(
    macos: bool,
    get_var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    if !macos && let Some(xdg) = validate_env_dir(get_var("XDG_CONFIG_HOME").as_deref()) {
        return Some(xdg);
    }
    let home = validate_env_dir(get_var("HOME").as_deref())?;
    Some(if macos {
        home.join("Library/Application Support")
    } else {
        home.join(".config")
    })
}

fn default_home_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        unix_home_dir_with(|name| std::env::var_os(name))
    }
    #[cfg(not(unix))]
    {
        validate_env_dir(dirs::home_dir().as_deref().map(Path::as_os_str))
    }
}

pub(super) fn default_config_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        unix_config_dir_with(cfg!(target_os = "macos"), |name| std::env::var_os(name))
    }
    #[cfg(not(unix))]
    {
        #[cfg(windows)]
        if let Some(dir) = validate_env_dir(std::env::var_os("APPDATA").as_deref()) {
            return Some(dir);
        }
        validate_env_dir(dirs::config_dir().as_deref().map(Path::as_os_str))
    }
}

fn resolve_hermes_home(
    hermes_env: Option<&OsStr>,
    home_dir: Option<&Path>,
    denied: bool,
) -> Option<PathBuf> {
    if let Some(h) = hermes_env.filter(|h| !h.is_empty()) {
        return Some(PathBuf::from(h));
    }
    if denied {
        return None;
    }
    home_dir.map(|h| h.join(".hermes"))
}

impl FileScopeContext {
    /// This machine's folders. Wings has no bundled gateway, so it registers
    /// the local Hermes home a CLI would use (`HERMES_HOME`, else `~/.hermes`).
    pub fn from_env() -> Self {
        let home_dir = default_home_dir();
        let mut ctx = Self {
            home_dir: home_dir.clone(),
            temp_dirs: if cfg!(windows) {
                vec![std::env::temp_dir()]
            } else {
                vec![std::env::temp_dir(), PathBuf::from("/tmp")]
            },
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
            hermes_homes: Vec::new(),
        };
        let hermes = resolve_hermes_home(
            std::env::var_os("HERMES_HOME").as_deref(),
            home_dir.as_deref(),
            crate::real_web_view_denied(),
        );
        if let Some(h) = hermes {
            ctx.set_sensitive_hermes_home(&h);
        }
        ctx
    }

    /// Desktop: `setSensitiveHermesHome`, Hermes Desktop (`hardening.ts:330-348`).
    pub fn set_sensitive_hermes_home(&mut self, home: &Path) {
        let joined = self.cwd.join(home);
        let given = lexical_normalize(&joined);
        let mut homes = vec![given.clone()];
        if let Ok(real) = std::fs::canonicalize(&joined)
            && real != given
        {
            homes.push(real);
        }
        self.hermes_homes = homes;
    }

    /// Each Hermes home and every `profiles/<name>` under it.
    fn homes_and_profiles(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for home in &self.hermes_homes {
            out.push(home.clone());
            if let Ok(entries) = std::fs::read_dir(home.join("profiles")) {
                for e in entries.flatten() {
                    out.push(home.join("profiles").join(e.file_name()));
                }
            }
        }
        out
    }
}

/// Lowercase with `/` separators. Desktop: `normalizeSensitivePath`, Hermes Desktop (`hardening.ts:315-319`).
pub(super) fn normalize_sensitive_path(p: &str) -> String {
    let p = if cfg!(windows) {
        strip_windows_verbatim_drive(p).unwrap_or(p)
    } else {
        p
    };
    p.replace('\\', "/").to_lowercase()
}

/// Desktop: `credentialStoreRel`, Hermes Desktop (`hardening.ts:363-371`).
fn credential_store_rel(normalized: &str, root: &str) -> Option<String> {
    let from_root = normalized.strip_prefix(&format!("{root}/"))?;
    let mut parts = from_root.splitn(3, '/');
    if let (Some("profiles"), Some(name), Some(rel)) = (parts.next(), parts.next(), parts.next())
        && !name.is_empty()
        && !rel.is_empty()
    {
        return Some(rel.to_string());
    }
    Some(from_root.to_string())
}

/// Desktop: `isCredentialStoreRel`, Hermes Desktop (`hardening.ts:373-375`).
fn is_credential_store_rel(rel: &str) -> bool {
    HERMES_CREDENTIAL_FILES.contains(&rel)
        || HERMES_CREDENTIAL_DIRS
            .iter()
            .any(|d| rel == *d || rel.starts_with(&format!("{d}/")))
}

/// Where each home's and profile's stores really live (a symlinked store
/// puts the secret outside every registered root).
/// Desktop: `relocatedCredentialStores`, Hermes Desktop (`hardening.ts:381-413`).
fn relocated_credential_stores(ctx: &FileScopeContext) -> Vec<String> {
    let mut stores = Vec::new();
    for base in ctx.homes_and_profiles() {
        for rel in HERMES_CREDENTIAL_FILES
            .iter()
            .chain(HERMES_CREDENTIAL_DIRS.iter())
        {
            if let Ok(real) = std::fs::canonicalize(base.join(rel)) {
                stores.push(
                    normalize_sensitive_path(&real.to_string_lossy())
                        .trim_end_matches('/')
                        .to_string(),
                );
            }
        }
    }
    stores
}

/// Desktop: `hermesCredentialStoreReason`, Hermes Desktop (`hardening.ts:415-429`).
fn hermes_credential_store_reason(normalized: &str, ctx: &FileScopeContext) -> Option<String> {
    const REASON: &str = "Hermes credential stores are blocked.";
    for home in &ctx.hermes_homes {
        if home.as_os_str().is_empty() {
            continue;
        }
        let root = normalize_sensitive_path(&home.to_string_lossy());
        if let Some(rel) = credential_store_rel(normalized, root.trim_end_matches('/'))
            && is_credential_store_rel(&rel)
        {
            return Some(REASON.into());
        }
    }
    relocated_credential_stores(ctx)
        .iter()
        .any(|s| normalized == s || normalized.starts_with(&format!("{s}/")))
        .then(|| REASON.into())
}

/// Strips trailing `/` and `/.` segments so direct callers passing directory
/// paths such as `/.ssh/`, `/.aws/credentials/`, or `/.hermes/auth.json/.`
/// cannot bypass component or suffix checks.
fn trim_trailing_dir_markers(mut path: &str) -> &str {
    loop {
        let stripped = path.trim_end_matches('/');
        if let Some(rest) = stripped.strip_suffix("/.") {
            path = rest;
        } else {
            return stripped;
        }
    }
}

/// Why a local file may never be shown, or `None`.
/// Desktop: `sensitiveFileBlockReason`, Hermes Desktop (`hardening.ts:431-478`).
pub fn sensitive_file_block_reason(path: &str, ctx: &FileScopeContext) -> Option<String> {
    let normalized = normalize_sensitive_path(path);
    let trimmed = trim_trailing_dir_markers(&normalized);
    let basename = trimmed.rsplit('/').next().unwrap_or("");
    if basename.is_empty() {
        return None;
    }
    let ext = basename
        .rfind('.')
        .filter(|i| *i > 0)
        .map(|i| &basename[i..])
        .unwrap_or("");
    if trimmed.split('/').any(|s| s == ".ssh") {
        return Some("SSH key/config files are blocked.".into());
    }
    if trimmed.split('/').any(|s| s == ".gnupg") {
        return Some("GPG key material is blocked.".into());
    }
    if trimmed.ends_with("/.aws/credentials") || trimmed == ".aws/credentials" {
        return Some("AWS credential files are blocked.".into());
    }
    if basename == ".env" {
        return Some(".env files are blocked because they commonly contain secrets.".into());
    }
    if let Some(suffix) = basename.strip_prefix(".env.")
        && !SAFE_ENV_SUFFIXES.contains(&suffix)
    {
        return Some(format!(
            "{basename} is blocked because it appears to contain environment secrets."
        ));
    }
    // /^id_(rsa|dsa|ecdsa|ed25519)(?:\..+)?$/ and not .pub
    if let Some(rest) = basename.strip_prefix("id_") {
        let algo_ok = ["rsa", "dsa", "ecdsa", "ed25519"].iter().any(|a| {
            rest.strip_prefix(a)
                .is_some_and(|tail| tail.is_empty() || (tail.starts_with('.') && tail.len() > 1))
        });
        if algo_ok && !basename.ends_with(".pub") {
            return Some("SSH private key files are blocked.".into());
        }
    }
    if SENSITIVE_EXTENSIONS.contains(&ext) {
        return Some(format!("{ext} key/certificate files are blocked."));
    }
    if matches!(basename, ".npmrc" | ".netrc" | ".pypirc") {
        return Some(format!(
            "{basename} is blocked because it may include auth credentials."
        ));
    }
    hermes_credential_store_reason(trimmed, ctx)
}

/// Strips a strict Windows verbatim drive prefix (`\\?\<A-Za-z>:\`) to `<A-Za-z>:\...`.
fn strip_windows_verbatim_drive(path: &str) -> Option<&str> {
    let b = path.as_bytes();
    (b.len() >= 7
        && b.starts_with(br"\\?\")
        && b[4].is_ascii_alphabetic()
        && b[5] == b':'
        && b[6] == b'\\')
        .then(|| &path[4..])
}

fn reject_unsafe_path_syntax_with(p: &str, windows: bool, allow_verbatim: bool) -> Option<&str> {
    let raw = p.trim();
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let (candidate, stripped_verbatim) = if windows
        && allow_verbatim
        && let Some(rest) = strip_windows_verbatim_drive(raw)
    {
        if matches!(rest.as_bytes().get(3), Some(b'\\' | b'/')) {
            return None;
        }
        (rest, true)
    } else {
        (raw, false)
    };
    let n = candidate.replace('\\', "/").to_lowercase();
    if n.starts_with("//?/")
        || n.starts_with("//./")
        || (windows && n.starts_with("//"))
        || n.starts_with("globalroot/device/")
        || n.contains("/globalroot/device/")
        || (stripped_verbatim
            && (n.contains("//?/") || n.contains("//./") || n.split('/').any(|s| s == "..")))
    {
        return None;
    }
    Some(candidate)
}

/// Desktop: `rejectUnsafePathSyntax`, Hermes Desktop (`hardening.ts:526-553`).
pub(super) fn reject_unsafe_path_syntax(p: &str) -> Option<&str> {
    reject_unsafe_path_syntax_with(p, cfg!(windows), cfg!(windows))
}

/// A `file:` URL, `~/` path or path (relative to `ctx.cwd`), as an absolute
/// path; `None` when unsafe or malformed. A file URL is percent-decoded once,
/// and an encoded `/` (and `\` on Windows) is refused, as Node's
/// `fileURLToPath` does.
/// Desktop: `resolveRequestedPathForIpc`, Hermes Desktop (`hardening.ts:583-622`).
pub fn requested_local_path(value: &str, ctx: &FileScopeContext) -> Option<PathBuf> {
    let mut raw = reject_unsafe_path_syntax(value)?.to_string();
    if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
        let home = ctx.home_dir.clone().filter(|h| !h.as_os_str().is_empty())?;
        raw = home
            .join(raw[1..].trim_start_matches(['/', '\\']))
            .to_string_lossy()
            .into_owned();
    }
    // Byte-wise, so a non-ASCII first character never splits a char
    // (Desktop: `/^file:/i.test(raw)`, Hermes Desktop (`hardening.ts:597`)).
    if has_file_scheme_prefix(&raw) {
        if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return None;
        }
        let parsed = url::Url::parse(&raw).ok()?;
        if parsed.scheme() != "file"
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.port().is_some()
        {
            return None;
        }
        if let Some((_, rest)) = raw.split_once("://")
            && rest
                .split(['/', '?', '#', '\\'])
                .next()
                .is_some_and(|auth| auth.contains(['@', ':']))
        {
            return None;
        }
        let path_lower = parsed.path().to_ascii_lowercase();
        if path_lower.contains("%2f") || (cfg!(windows) && path_lower.contains("%5c")) {
            return None;
        }
        let resolved = parsed.to_file_path().ok()?;
        reject_unsafe_path_syntax_with(&resolved.to_string_lossy(), cfg!(windows), false)?;
        return Some(lexical_normalize(&resolved));
    }
    Some(lexical_normalize(&ctx.cwd.join(&raw)))
}

/// Desktop's `/^file:/i`: the first five bytes, ASCII case-insensitive, no trimming.
pub(super) fn has_file_scheme_prefix(raw: &str) -> bool {
    raw.as_bytes()
        .get(..5)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"file:"))
}

/// Folds `.`/`..` and `/` separators after a Windows verbatim (`\\?\`) anchor
/// without popping past `Prefix`/`RootDir` or altering non-UTF-8 code units.
#[cfg(any(windows, test))]
fn fold_windows_verbatim(u: &[u16]) -> Option<Vec<u16>> {
    const BS: u16 = b'\\' as u16;
    const FS: u16 = b'/' as u16;
    const DOT: u16 = b'.' as u16;
    u.strip_prefix(&[BS, BS, b'?' as u16, BS])?;
    let eq = |s: &[u16], b: &[u8]| {
        let ok = |(&c, &x): (&u16, &u8)| c <= 0x7f && (c as u8).eq_ignore_ascii_case(&x);
        s.len() == b.len() && s.iter().zip(b).all(ok)
    };
    let take = |p: &mut usize| {
        let n = u[*p..].iter().position(|&c| c == BS)?;
        let s = &u[*p..*p + n];
        *p += n + 1;
        (!s.is_empty() && !s.contains(&FS) && !matches!(s, [DOT] | [DOT, DOT])).then_some(s)
    };
    let (mut anchor, ns): (_, &[&[u8]]) = (4, &[b"global", b"globalroot", b"global??", b"??"]);
    let mut head = take(&mut anchor)?;
    while ns.iter().any(|b| eq(head, b)) {
        head = take(&mut anchor)?;
    }
    let extra = 2 * usize::from(eq(head, b"unc")) + usize::from(eq(head, b"device"));
    for _ in 0..extra {
        take(&mut anchor)?;
    }
    let mut segs: Vec<&[u16]> = Vec::new();
    for seg in u[anchor..].split(|&c| c == BS || c == FS) {
        if seg == [DOT, DOT] {
            segs.pop();
        } else if !matches!(seg, [] | [DOT]) {
            segs.push(seg);
        }
    }
    let mut out = u[..anchor].to_vec();
    out.extend(segs.join(&BS));
    Some(out)
}

/// `path.resolve`'s lexical `.`/`..` folding.
pub(super) fn lexical_normalize(p: &Path) -> PathBuf {
    #[cfg(windows)]
    if p.as_os_str().as_encoded_bytes().starts_with(br"\\?\") {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let wide: Vec<u16> = p.as_os_str().encode_wide().collect();
        if let Some(norm) = fold_windows_verbatim(&wide) {
            return PathBuf::from(std::ffi::OsString::from_wide(&norm));
        }
        return p.to_path_buf();
    }
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            c if is_parent_dir(&c) => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The real path of a local file, or `None` when it does not resolve or is
/// sensitive under its requested name or its real name.
/// Desktop: `realLocalPath`, Hermes Desktop (`preview-file-scope.ts:53-61`), plus the
/// real-path check in `previewFileVerdict` (`:28`).
pub fn real_local_path(value: &str, ctx: &FileScopeContext) -> Option<PathBuf> {
    let requested = requested_local_path(value, ctx)?;
    if sensitive_file_block_reason(&requested.to_string_lossy(), ctx).is_some() {
        return None;
    }
    let real = std::fs::canonicalize(&requested).ok()?;
    if sensitive_file_block_reason(&real.to_string_lossy(), ctx).is_some() {
        return None;
    }
    Some(real)
}

/// Where a tab's committed `file://` document lives.
/// Desktop: `PreviewFilePin`, Hermes Desktop (`preview-file-scope.ts:9-14`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilePin {
    /// The document; `None` for a directory listing.
    pub file: Option<PathBuf>,
    /// The folder is shared, so the page may load only itself.
    pub file_only: bool,
    pub root: PathBuf,
}

impl FilePin {
    /// The pin's identity, and what its documents may read: the folder, or
    /// only the document when the folder is shared. Each distinct key gets its
    /// own `hermes-preview:` token, so its own web origin.
    pub fn read_access(&self) -> &Path {
        match (&self.file, self.file_only) {
            (Some(file), true) => file,
            _ => &self.root,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathStyle {
    Posix,
    Windows,
}

impl PathStyle {
    pub fn native() -> Self {
        if cfg!(windows) {
            PathStyle::Windows
        } else {
            PathStyle::Posix
        }
    }
}

/// Exact string containment; names are never trimmed or case-folded.
/// Desktop: `pathIsWithin`, Hermes Desktop (`preview-file-scope.ts:45-49`).
pub(super) fn path_is_within(target: &str, root: &str, style: PathStyle) -> bool {
    if root.is_empty() || target.contains('\0') || root.contains('\0') {
        return false;
    }
    let has_parent_dir = match style {
        PathStyle::Windows => target.split(['\\', '/']).any(|s| s == ".."),
        PathStyle::Posix => target.split('/').any(|s| s == ".."),
    };
    if has_parent_dir {
        return false;
    }
    let sep = if style == PathStyle::Windows {
        '\\'
    } else {
        '/'
    };
    let prefix = if root.ends_with(sep) {
        root.to_string()
    } else {
        format!("{root}{sep}")
    };
    target == root || target.starts_with(&prefix)
}

/// Desktop: `realFolder`, Hermes Desktop (`preview-file-scope.ts:90-100`).
pub(super) fn real_folder(folder: &Path, ctx: &FileScopeContext) -> Option<String> {
    if folder.as_os_str().is_empty() {
        return None;
    }
    let abs = ctx.cwd.join(folder);
    let real = std::fs::canonicalize(&abs).unwrap_or_else(|_| lexical_normalize(&abs));
    Some(real.to_string_lossy().into_owned())
}

/// Home, temp and anything inside a Hermes or profile home are shared folders.
/// Desktop: `isSharedFolder`, Hermes Desktop (`preview-file-scope.ts:67-85`).
pub(super) fn is_shared_folder(root: &str, ctx: &FileScopeContext) -> bool {
    let folders = ctx.home_dir.iter().chain(ctx.temp_dirs.iter());
    if folders
        .filter_map(|f| real_folder(f, ctx))
        .any(|f| f == root)
    {
        return true;
    }
    ctx.homes_and_profiles()
        .iter()
        .filter_map(|h| real_folder(h, ctx))
        .any(|home| path_is_within(root, &home, PathStyle::native()))
}

/// The pin for a committed main-frame URL; `None` for non-file pages and files
/// that no longer resolve. Desktop: `previewFilePinFor`, Hermes Desktop (`preview-file-scope.ts:103-115`).
pub fn file_pin_for(url: &str, ctx: &FileScopeContext) -> Option<FilePin> {
    // `/^file:/i` with no trimming (Hermes Desktop (`preview-file-scope.ts:104`)).
    if !has_file_scheme_prefix(url) {
        return None;
    }
    let real = real_local_path(url, ctx)?;
    let file = if real.is_dir() {
        None
    } else {
        Some(real.clone())
    };
    let root = match &file {
        Some(_) => real
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| real.clone()),
        None => real.clone(),
    };
    let shared = root.parent().is_none() || is_shared_folder(&root.to_string_lossy(), ctx);
    Some(FilePin {
        file,
        file_only: shared,
        root,
    })
}

/// Whether a page may load local file `target` (already real, `None` when it
/// does not resolve or was requested by a credential name). Top-level loads
/// may open any non-sensitive file; everything else must sit inside the
/// committed document's folder, or be that document when the folder is shared.
/// Desktop: `previewFileVerdict`, Hermes Desktop (`preview-file-scope.ts:22-41`).
pub fn file_verdict(
    target: Option<&str>,
    main_frame: bool,
    pin: Option<&FilePin>,
    style: PathStyle,
    ctx: &FileScopeContext,
) -> bool {
    let Some(target) = target else { return false };
    if target.contains('\0') || sensitive_file_block_reason(target, ctx).is_some() {
        return false;
    }
    if main_frame {
        return true;
    }
    let Some(pin) = pin else { return false };
    if pin.file_only {
        pin.file.as_deref().map(|f| f.to_string_lossy()).as_deref() == Some(target)
    } else {
        path_is_within(target, &pin.root.to_string_lossy(), style)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_is_within_rejects_empty_root_nul_and_parent_dir() {
        assert!(!path_is_within("/etc/passwd", "", PathStyle::Posix));
        assert!(!path_is_within("\\etc\\passwd", "", PathStyle::Windows));
        assert!(!path_is_within("/tmp/ab", "/tmp/a", PathStyle::Posix));
        assert!(!path_is_within("/tmp/a/../b", "/tmp/a", PathStyle::Posix));
        assert!(path_is_within("/tmp/a/x..y", "/tmp/a", PathStyle::Posix));
        assert!(!path_is_within("/tmp/a/x\0y", "/tmp/a", PathStyle::Posix));
        assert!(!path_is_within(
            "C:\\Users\\Ana\\Site\\..\\Other\\x.txt",
            "C:\\Users\\Ana\\Site",
            PathStyle::Windows
        ));
        assert!(!path_is_within(
            "C:\\Users\\Ana\\Site/../Other/x.txt",
            "C:\\Users\\Ana\\Site",
            PathStyle::Windows
        ));
    }

    #[cfg(unix)]
    #[test]
    fn unix_home_and_config_dirs_reject_bad_env_and_split_os_paths() {
        use std::ffi::OsString;

        let home_of = |h: Option<&str>| {
            unix_home_dir_with(|k| (k == "HOME").then(|| h.map(OsString::from)).flatten())
        };
        let cfg_of = |macos: bool, h: Option<&str>, xdg: Option<&str>| {
            unix_config_dir_with(macos, |k| match k {
                "HOME" => h.map(OsString::from),
                "XDG_CONFIG_HOME" => xdg.map(OsString::from),
                _ => None,
            })
        };

        for bad in [None, Some(""), Some("rel/dir"), Some("/tmp/a/../b")] {
            assert_eq!(home_of(bad), None, "home={bad:?}");
            assert_eq!(cfg_of(false, bad, None), None, "linux home={bad:?}");
            assert_eq!(cfg_of(true, bad, None), None, "macos home={bad:?}");
            assert_eq!(
                cfg_of(false, Some("/tmp/h"), bad),
                Some(PathBuf::from("/tmp/h/.config")),
                "linux xdg={bad:?}"
            );
        }
        assert_eq!(home_of(Some("/tmp/h")), Some(PathBuf::from("/tmp/h")));
        assert_eq!(
            cfg_of(false, Some("/tmp/h"), Some("/tmp/xdg")),
            Some(PathBuf::from("/tmp/xdg"))
        );
        assert_eq!(
            cfg_of(false, None, Some("/tmp/xdg")),
            Some(PathBuf::from("/tmp/xdg"))
        );
        assert_eq!(cfg_of(true, None, Some("/tmp/xdg")), None);
        assert_eq!(
            cfg_of(true, Some("/tmp/h"), Some("/tmp/xdg")),
            Some(PathBuf::from("/tmp/h/Library/Application Support"))
        );
    }

    #[test]
    fn resolve_hermes_home_skips_default_home_when_denied() {
        let home = Path::new("/tmp/fake-home");
        assert_eq!(resolve_hermes_home(None, Some(home), true), None);
        assert_eq!(
            resolve_hermes_home(Some(OsStr::new("")), Some(home), true),
            None
        );
        assert_eq!(
            resolve_hermes_home(Some(OsStr::new("/tmp/iso")), Some(home), true),
            Some(PathBuf::from("/tmp/iso"))
        );
        assert_eq!(
            resolve_hermes_home(None, Some(home), false),
            Some(PathBuf::from("/tmp/fake-home/.hermes"))
        );
    }

    #[test]
    fn reject_unsafe_path_syntax_strips_only_strict_windows_verbatim_drive() {
        let win = |p| reject_unsafe_path_syntax_with(p, true, true);
        let win_url = |p| reject_unsafe_path_syntax_with(p, true, false);
        assert_eq!(win(r"\\?\C:\site\index.html"), Some(r"C:\site\index.html"));
        assert_eq!(win(r"\\?\c:\a\x..y"), Some(r"c:\a\x..y"));
        assert_eq!(win(r"\\?\D:\"), Some(r"D:\"));
        assert_eq!(win(r"\\?\C:\日本語\p.html"), Some(r"C:\日本語\p.html"));
        assert_eq!(win_url(r"\\?\C:\a"), None);
        assert_eq!(win_url(r"\\s\sh"), None);
        assert!(reject_unsafe_path_syntax_with(r"\\?\C:\a", false, false).is_none());
        let bad = concat!(
            r"\\?\UNC\s\sh \\?\Volume{1}\a \\.\COM1 \\s\sh //s/sh ",
            r"\\?\C: \\?\C:rel \\?\C:/a //?/C:\a \\?\1:\a \\?\é:\a ",
            r"\\?\C:\foo\..\bar \\?\C:\foo/../bar \\?\C:\.. ",
            r"\\?\C:\\a \\?\C:\/a \\?\C:\\?\C:\a \\?\\\?\C:\a ",
            r"\\?\C:\a\\?\C:\b \\?\C:\GLOBALROOT\Device\x",
        );
        for case in bad.split_whitespace() {
            assert_eq!(win(case), None, "{case:?}");
        }
    }

    #[test]
    fn fold_windows_verbatim_normalizes_and_clamps_at_anchor() {
        let f = |s: &str| {
            fold_windows_verbatim(&s.encode_utf16().collect::<Vec<_>>())
                .map(|v| String::from_utf16(&v).unwrap())
        };
        for (input, want) in [
            (r"\\?\C:\work\a/./b/../c", r"\\?\C:\work\a\c"),
            (r"\\?\C:\work\.\a//b\\\..\c/", r"\\?\C:\work\a\c"),
            (r"\\?\C:\work\../../../etc", r"\\?\C:\etc"),
            (r"\\?\C:\work\..\..", r"\\?\C:\"),
            (r"\\?\C:\.", r"\\?\C:\"),
            (r"\\?\C:\x..y\..z", r"\\?\C:\x..y\..z"),
            (r"\\?\UNC\srv\sh\a/./b/../../..", r"\\?\UNC\srv\sh\"),
            (r"\\?\unc\srv\sh\a/..\b", r"\\?\unc\srv\sh\b"),
            (r"\\?\Volume{1}\a/./b/../../c", r"\\?\Volume{1}\c"),
            (r"\\?\GLOBAL\C:\work\..\..\D:\x", r"\\?\GLOBAL\C:\D:\x"),
            (r"\\?\??\C:\work\..\..", r"\\?\??\C:\"),
            (r"\\?\GlobalRoot\??\C:\a\..\..", r"\\?\GlobalRoot\??\C:\"),
        ] {
            assert_eq!(f(input).as_deref(), Some(want), "{input:?}");
        }
        for root in r"\\?\GlobalRoot\Device\HarddiskVolume1\ \\?\GLOBAL\UNC\srv\sh\".split(' ') {
            assert_eq!(f(&format!("{root}a/../../..")).as_deref(), Some(root));
        }
        let skip = concat!(
            r"C:\a \\.\COM1 \\?\C: \\?\C:/a \\?\C:/a\b ",
            r"\\?\\a \\?\UNC\s \\?\UNC\s\sh \\?\UNC\\sh\a \\?\UNC\s\\a ",
            r"\\?\GLOBAL\ \\?\GLOBAL\C: \\?\GLOBAL\..\a \\?\GlobalRoot\Device\ ",
            r"\\?\GlobalRoot\Device\Vol1 \\?\GlobalRoot\Device\..\a \\?\UNC\..\sh\a",
        );
        for case in skip.split_whitespace() {
            assert_eq!(f(case), None, "{case:?}");
        }
        let (a, b) = (r"\\?\C:\".encode_utf16(), "/./b/../c".encode_utf16());
        let raw: Vec<u16> = a.clone().chain([0xD800]).chain(b).collect();
        let want: Vec<u16> = a.chain([0xD800, b'\\' as u16, b'c' as u16]).collect();
        assert_eq!(fold_windows_verbatim(&raw), Some(want));
    }
}
