//! Desktop plugin repository installer and `hermes://plugin/install`
//! deep-link parser mirroring Hermes Desktop `6ecdb1f5` (`desktop-plugin-install.ts`,
//! `desktop-plugins-root.ts`, `deeplink-routes.ts`, and `global.d.ts`).
//!
//! Deep links never auto-install; callers route parsed actions into the confirmation
//! modal. Filesystem staging and Git subprocess helpers live in the private
//! `bridge_ops_plugin_install_{fs,git}` submodules so each file stays `<= 800` LOC.

#[path = "bridge_ops_plugin_install_fs.rs"]
mod fs_ops;
#[path = "bridge_ops_plugin_install_git.rs"]
mod git_ops;

use crate::runtime::sanitize_error_message;
use crate::upstream::bridge_ops::themes::has_ctrl;
pub use fs_ops::{detect_plugin_components, install_from_staged_dir};
pub use git_ops::resolve_git_binary;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use std::{fmt, fs};
pub const PACKAGE_MARKER: &str = ".hermes-package.json";
pub const INSTALL_ORIGIN: &str = ".hermes-origin.json";
pub const PLUGIN_ENTRY_FILE: &str = "plugin.js";
pub const PLUGIN_SOURCE_MAX_BYTES: u64 = 16 * 1024 * 1024;
pub const DESKTOP_TREE_MAX_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_PLUGIN_FILES: usize = 2_000;
pub const MAX_PLUGIN_DIR_DEPTH: usize = 64;
pub const MAX_DEEP_LINK_BYTES: usize = 2_048;
pub const MAX_PLUGIN_ID_CHARS: usize = 128;
pub const GIT_TIMEOUT_SECS: u64 = 300;
pub const WINDOWS_CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
pub(super) const NULL_DEVICE: &str = "NUL";
#[cfg(not(windows))]
pub(super) const NULL_DEVICE: &str = "/dev/null";
const GITHUB_HTTPS_PREFIX: &str = "https://github.com/";

/// Hardened environment overrides applied to every `git` subprocess.
pub const fn git_hardened_env() -> [(&'static str, &'static str); 7] {
    [
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", NULL_DEVICE),
        ("GIT_ASKPASS", "echo"),
        ("SSH_ASKPASS", "echo"),
        ("GIT_ALLOW_PROTOCOL", "https"),
        ("GIT_LFS_SKIP_SMUDGE", "1"),
    ]
}
/// Hardened `-c key=value` pairs prepended to every `git` subprocess.
pub const fn git_hardened_config_pairs() -> [(&'static str, &'static str); 5] {
    [
        ("core.symlinks", "false"),
        ("core.hooksPath", NULL_DEVICE),
        ("core.fsmonitor", "false"),
        ("protocol.file.allow", "never"),
        ("submodule.recurse", "false"),
    ]
}

/// Supported inbound deep-link URL schemes (`hermes-dev` mirrors dev builds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeepLinkScheme {
    Hermes,
    HermesDev,
}
/// Legacy single-half deep-link hint (`plugin-agent` or `plugin-desktop`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginInstallLegacyHint {
    Agent,
    Desktop,
}
/// Validated HTTPS GitHub repository specification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginRepoSpec {
    pub owner: String,
    pub repo: String,
    pub git_url: String,
    pub git_ref: Option<String>,
    pub subpath: Option<String>,
}
impl PluginRepoSpec {
    /// Stable folder name matching Electron's `desktopPluginFolderName`.
    pub fn default_folder_name(&self) -> &str {
        self.subpath
            .as_deref()
            .and_then(|s| s.split('/').rfind(|p| !matches!(*p, "" | "." | "desktop")))
            .unwrap_or(&self.repo)
    }
}
/// Parsed deep-link routing outcome for plugin installation and launch links.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeepLinkAction {
    PluginInstall {
        scheme: DeepLinkScheme,
        spec: PluginRepoSpec,
        plugin_id: Option<String>,
        enable: bool,
        force: bool,
        legacy_hint: Option<PluginInstallLegacyHint>,
    },
    PluginCatalogInstall {
        scheme: DeepLinkScheme,
        name: String,
    },
    Launch {
        scheme: DeepLinkScheme,
    },
    Ignore,
}

impl DeepLinkAction {
    /// Serializes a plugin install action into `{ kind, name, params }` for `onDeepLink`.
    pub fn to_bridge_payload(&self) -> Option<Value> {
        let Self::PluginInstall {
            spec,
            plugin_id,
            enable,
            force,
            legacy_hint,
            ..
        } = self
        else {
            return match self {
                Self::PluginCatalogInstall { name, .. } => {
                    Some(json!({"kind":"plugin","name":"install","params":{"catalog":name}}))
                }
                _ => None,
            };
        };
        let (kind, name) = match legacy_hint {
            None => ("plugin", "install"),
            Some(PluginInstallLegacyHint::Agent) => ("plugin-agent", ""),
            Some(PluginInstallLegacyHint::Desktop) => ("plugin-desktop", ""),
        };
        let sub = spec.subpath.as_deref();
        let repo = sub.map_or_else(|| spec.git_url.clone(), |s| format!("{}#{s}", spec.git_url));
        let (en, fo) = (bit(*enable), bit(*force));
        let mut params = json!({"repo": repo, "enable": en, "force": fo});
        put(&mut params, "ref", spec.git_ref.as_deref());
        put(&mut params, "subpath", sub);
        put(&mut params, "id", plugin_id.as_deref());
        Some(json!({"kind": kind, "name": name, "params": params}))
    }
}

/// Catalog provenance sidecar written to `.hermes-origin.json` (matches `InstallOrigin`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginOriginRecord {
    pub catalog_name: String,
    pub repo: String,
    pub sha: String,
    pub pin: Option<String>,
}

impl PluginOriginRecord {
    pub fn validate(&self) -> Result<(), String> {
        let c_ok = is_valid_catalog_name(&self.catalog_name);
        check(c_ok, "invalid catalogName")?;
        let r = self.repo.trim();
        let r_ok = !r.is_empty() && r.len() <= MAX_DEEP_LINK_BYTES && !has_ctrl(r);
        check(r_ok, "invalid repo in origin record")?;
        let s_ok = is_commit_sha(&self.sha) && self.pin.as_deref().is_none_or(is_commit_sha);
        check(s_ok, "origin sha/pin must be a 40-char lowercase hex SHA")
    }
    pub fn to_json_value(&self) -> Value {
        let mut v = json!({"catalogName":self.catalog_name,"repo":self.repo,"sha":self.sha});
        let pin = self.pin.as_deref().filter(|p| *p != self.sha);
        put(&mut v, "pin", pin);
        v
    }

    pub fn to_json_pretty(&self) -> Result<String, String> {
        self.validate()?;
        pretty_json(&self.to_json_value())
    }
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let v: Value = serde_json::from_str(raw).map_err(|e| format!("invalid origin: {e}"))?;
        let o = v.as_object().ok_or("origin record must be a JSON object")?;
        let req = |k| {
            obj_str(o, k)
                .map(str::to_owned)
                .ok_or_else(|| format!("missing '{k}'"))
        };
        let pin = match o.get("pin") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return Err("origin 'pin' must be a string".into()),
        };
        let (catalog_name, repo, sha) = (req("catalogName")?, req("repo")?, req("sha")?);
        let rec = Self {
            catalog_name,
            repo,
            sha,
            pin,
        };
        rec.validate()?;
        Ok(rec)
    }
}

/// Detected plugin halves in a repository subdirectory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginComponentDetection {
    pub agent: bool,
    pub desktop: bool,
    pub agent_name: Option<String>,
    pub desktop_source_subdir: Option<String>,
}
/// Result returned by [`probe_plugin_repo`], matching Electron's `PluginProbeResult`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginProbeResult {
    pub ok: bool,
    pub agent: bool,
    pub desktop: bool,
    pub agent_name: Option<String>,
    pub desktop_name: Option<String>,
    pub sha: Option<String>,
    pub declared_capabilities: Option<Vec<String>>,
    pub error: Option<String>,
}
impl PluginProbeResult {
    fn err(msg: &str) -> Self {
        Self {
            error: Some(sanitize_error_message(msg, &[])),
            ..Self::default()
        }
    }
    pub fn to_json(&self) -> Value {
        let mut v = json!({"ok":self.ok,"agent":self.agent,"desktop":self.desktop,"agentName":self.agent_name,"desktopName":self.desktop_name,"warnings":[],"insecure":false});
        put(&mut v, "sha", self.sha.as_deref());
        put(&mut v, "error", self.error.as_deref());
        if let Some(c) = &self.declared_capabilities {
            v["declaredCapabilities"] = json!(c);
        }
        v
    }
}
/// Options accepted by [`install_desktop_plugin`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopPluginInstallOptions {
    pub force: bool,
    pub sha: Option<String>,
    pub catalog_name: Option<String>,
}
/// Result returned by [`install_desktop_plugin`], matching Electron's `DesktopPluginInstallResult`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopPluginInstallResult {
    pub ok: bool,
    pub plugin_name: Option<String>,
    pub path: Option<String>,
    pub error: Option<String>,
    pub source_moved: bool,
    pub exists: bool,
}
impl DesktopPluginInstallResult {
    fn err(msg: &str) -> Self {
        Self {
            error: Some(sanitize_error_message(msg, &[])),
            ..Self::default()
        }
    }
    pub fn to_json(&self) -> Value {
        let mut v = json!({"ok": self.ok});
        put(&mut v, "pluginName", self.plugin_name.as_deref());
        put(&mut v, "path", self.path.as_deref());
        put(&mut v, "error", self.error.as_deref());
        let _ = (
            self.source_moved.then(|| v["sourceMoved"] = true.into()),
            self.exists.then(|| v["exists"] = true.into()),
        );
        v
    }
}
/// Errors returned by [`install_from_staged_dir`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginInstallError {
    InvalidPluginId(String),
    InvalidOrigin(String),
    InvalidSource(String),
    SymlinkRejected(PathBuf),
    EntryTooLarge { bytes: u64, limit: u64 },
    TreeTooLarge { bytes: u64, limit: u64 },
    TooManyFiles { count: usize, limit: usize },
    UnifiedHalfProtected(String),
    AlreadyExists(String),
    Io(String),
}
impl fmt::Display for PluginInstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPluginId(m) | Self::InvalidOrigin(m) => f.write_str(m),
            Self::InvalidSource(m) | Self::Io(m) => f.write_str(m),
            Self::SymlinkRejected(r) => write!(f, "symbolic link: {}", r.display()),
            Self::EntryTooLarge { bytes, limit } => write!(f, "plugin.js {bytes} > {limit}."),
            Self::TreeTooLarge { bytes, limit } => write!(f, "tree {bytes} > {limit}."),
            Self::TooManyFiles { count, limit } => write!(f, "{count} files > {limit}."),
            Self::UnifiedHalfProtected(id) => write!(f, "'{id}' is a unified package half."),
            Self::AlreadyExists(id) => write!(f, "Desktop plugin '{id}' already exists."),
        }
    }
}
impl std::error::Error for PluginInstallError {}
/// Metadata returned by a [`RepoFetcher`] after populating a destination directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedRepo {
    pub head_sha: String,
}
/// Errors returned by a [`RepoFetcher`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchError {
    Unavailable(String),
    CommitUnavailable(String),
    Failed(String),
}
/// Injectable repository clone/checkout backend (keeps unit tests offline and deterministic).
pub trait RepoFetcher {
    fn fetch_repo(
        &self,
        spec: &PluginRepoSpec,
        pin: Option<&str>,
        dest_dir: &Path,
    ) -> Result<FetchedRepo, FetchError>;
}
/// Production [`RepoFetcher`] invoking the local `git` CLI with hardened config/env.
#[derive(Clone, Debug)]
pub struct GitRepoFetcher {
    pub git_bin: PathBuf,
    pub timeout: Duration,
}
pub(super) fn check(cond: bool, msg: &'static str) -> Result<(), String> {
    cond.then_some(()).ok_or_else(|| msg.into())
}
pub(super) fn non_empty(s: &str) -> Option<&str> {
    let t = s.trim();
    (!t.is_empty()).then_some(t)
}

fn obj_str<'a>(o: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    o.get(k)?.as_str()
}

fn bit(b: bool) -> &'static str {
    if b { "1" } else { "0" }
}
fn put(v: &mut Value, k: &str, val: Option<&str>) {
    if let (Some(m), Some(s)) = (v.as_object_mut(), val) {
        m.insert(k.into(), s.into());
    }
}
fn pretty_json(v: &Value) -> Result<String, String> {
    serde_json::to_string_pretty(v)
        .map(|s| format!("{s}\n"))
        .map_err(|e| e.to_string())
}
fn is_slug_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}
/// Returns `true` when `s` is a lowercase 40-character hexadecimal Git object SHA.
pub fn is_commit_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
/// Returns `true` when `name` matches `PLUGIN_CATALOG_NAME_RE` and contains no `..`.
pub fn is_valid_catalog_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=64).contains(&b.len())
        && b[0].is_ascii_alphanumeric()
        && !name.contains("..")
        && b.iter().copied().all(is_slug_byte)
}
/// Trims leading/trailing whitespace matching Python's `str.strip()` (keeps `U+FEFF`).
pub fn strip_like_python(text: &str) -> &str {
    let ws = |c| matches!(c, '\t'..='\r'|'\x1c'..=' '|'\u{85}'|'\u{a0}'|'\u{1680}'|'\u{2000}'..='\u{200a}'|'\u{2028}'|'\u{2029}'|'\u{202f}'|'\u{205f}'|'\u{3000}');
    text.trim_matches(ws)
}
/// Returns `true` for Windows reserved device names (`WIN_RESERVED_RE`).
pub fn is_windows_reserved_name(name: &str) -> bool {
    let l = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_lowercase();
    let base = matches!(
        l.as_str(),
        "con" | "prn" | "aux" | "nul" | "conin$" | "conout$" | "clock$"
    );
    let dev = l.strip_prefix("com").or_else(|| l.strip_prefix("lpt"));
    base || dev.is_some_and(|s| {
        s.chars().count() == 1 && matches!(s.chars().next(), Some('0'..='9' | '¹' | '²' | '³'))
    })
}
/// Validates a plugin folder/id slug (no `..`, `/`, `\`, control chars, or Windows reserved names).
pub fn validate_plugin_id(id: &str) -> Result<(), PluginInstallError> {
    let ok = (1..=MAX_PLUGIN_ID_CHARS).contains(&id.len())
        && !id.starts_with('.')
        && !id.ends_with('.')
        && !id.contains("..")
        && !has_ctrl(id);
    if ok
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id.bytes().all(is_slug_byte)
        && !is_windows_reserved_name(id)
    {
        return Ok(());
    }
    Err(PluginInstallError::InvalidPluginId(format!(
        "'{id}' is not a valid plugin folder name."
    )))
}
/// Validates a Git branch, tag, or SHA ref against option injection and traversal.
pub fn validate_git_ref(r: &str) -> Result<String, String> {
    let bad = r.is_empty() || r.len() > 256 || has_ctrl(r) || r.chars().any(char::is_whitespace);
    let bad =
        bad || r.starts_with(['-', '.', '/']) || r.ends_with(['.', '/']) || r.ends_with(".lock");
    let bad = bad || r.contains("..") || r.contains("//") || r.contains("@{");
    let ok = !bad && !r.contains(['\\', '~', '^', ':', '?', '*', '[', '%', '@']);
    check(ok, "Invalid Git ref.").map(|()| r.into())
}
/// Validates a repository-relative POSIX subdirectory path.
pub fn validate_subpath(r: &str) -> Result<String, String> {
    let ok = !r.is_empty() && r.len() <= 1_024 && !has_ctrl(r) && !r.starts_with(['/', '-']);
    let ok = ok && !r.contains(['\\', ':', '%', '@']);
    check(ok, "Invalid repository subpath.")?;
    let c = r.trim_end_matches('/');
    let seg = |s: &str| !matches!(s, "" | "." | "..") && !s.starts_with('-') && s.len() <= 255;
    let ok = !c.is_empty() && c.split('/').all(seg);
    check(ok, "Repository subpath escapes repo.").map(|()| c.into())
}

/// Parses and validates an HTTPS-only GitHub URL or `owner/repo` shorthand.
pub fn parse_and_validate_repo_spec(input: &str) -> Result<PluginRepoSpec, String> {
    check(
        input.len() <= MAX_DEEP_LINK_BYTES && !has_ctrl(input),
        "Invalid repo.",
    )?;
    let t = non_empty(input).ok_or("Plugin identifier is required.")?;
    check(
        !t.chars().any(char::is_whitespace) && !t.contains(['\\', '?']),
        "Invalid repo.",
    )?;
    let (https, body) = if let Some((sc, _)) = t.split_once("://") {
        let pfx = t.get(..GITHUB_HTTPS_PREFIX.len());
        let gh = pfx.is_some_and(|p| p.eq_ignore_ascii_case(GITHUB_HTTPS_PREFIX));
        check(
            sc.eq_ignore_ascii_case("https") && gh,
            "Only https://github.com/ allowed.",
        )?;
        (true, &t[GITHUB_HTTPS_PREFIX.len()..])
    } else {
        check(!t.starts_with('/'), "Use a GitHub URL or 'owner/repo'.")?;
        (false, t)
    };
    check(
        !body.contains(['@', ':']),
        "Credentials and explicit ports are not allowed.",
    )?;
    let (path_raw, hash) = body
        .split_once('#')
        .map_or((body, None), |(p, h)| (p, Some(h)));
    let parts: Vec<&str> = path_raw.trim_end_matches('/').split('/').collect();
    check(
        parts.len() >= 2 && parts.iter().all(|p| !p.is_empty()),
        "Use 'owner/repo'.",
    )?;
    let o = parts[0];
    let (rr, had_git) = parts[1]
        .strip_suffix(".git")
        .map_or((parts[1], false), |r| (r, true));
    let ob = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    let o_ok = (1..=39).contains(&o.len()) && !o.starts_with('-') && !o.ends_with('-');
    let r_ok = (1..=100).contains(&rr.len()) && !matches!(rr, "." | "..") && !rr.starts_with('-');
    check(
        o_ok && o.bytes().all(ob) && r_ok && !rr.contains("..") && rr.bytes().all(is_slug_byte),
        "Invalid owner/repo.",
    )?;
    let (mut git_ref, mut subpath) = (None, None);
    if parts.len() >= 3 {
        if !https || had_git {
            subpath = Some(validate_subpath(&parts[2..].join("/"))?);
        } else if matches!(parts[2], "tree" | "blob" | "commit") && parts.len() >= 4 {
            git_ref = Some(validate_git_ref(parts[3])?);
            if parts[2] == "tree" && parts.len() >= 5 {
                subpath = Some(validate_subpath(&parts[4..].join("/"))?);
            }
        } else {
            return Err("Unsupported GitHub URL path.".into());
        }
    }
    if let Some(h) = hash.filter(|h| !h.trim_end_matches('/').is_empty()) {
        let p = validate_subpath(h)?;
        check(
            subpath.as_deref().is_none_or(|e| e == p),
            "Conflicting subpaths.",
        )?;
        subpath = Some(p);
    }
    let (owner, repo, git_url) = (
        o.into(),
        rr.into(),
        format!("https://github.com/{o}/{rr}.git"),
    );
    Ok(PluginRepoSpec {
        owner,
        repo,
        git_url,
        git_ref,
        subpath,
    })
}

/// Parses and validates an inbound `hermes://` or `hermes-dev://` plugin install deep link.
pub fn parse_plugin_install_deep_link(uri: &str) -> Result<DeepLinkAction, String> {
    let ok = (1..=MAX_DEEP_LINK_BYTES).contains(&uri.len()) && !has_ctrl(uri);
    check(
        ok && !uri.chars().any(char::is_whitespace),
        "Invalid deep link.",
    )?;
    let (sc, rest) = uri.split_once("://").ok_or("Expected hermes:// scheme.")?;
    let scheme = if sc.eq_ignore_ascii_case("hermes") {
        DeepLinkScheme::Hermes
    } else if sc.eq_ignore_ascii_case("hermes-dev") {
        DeepLinkScheme::HermesDev
    } else {
        return Err("Expected hermes:// or hermes-dev:// scheme.".into());
    };
    let bf = rest.split_once('#').map_or(rest, |(a, _)| a);
    let (auth_path, query) = bf.split_once('?').unwrap_or((bf, ""));
    let (auth, raw_path) = auth_path.split_once('/').unwrap_or((auth_path, ""));
    check(
        !auth.is_empty() && !auth.contains(['@', ':', '\\', '%']),
        "Invalid authority.",
    )?;
    let kind = auth.to_ascii_lowercase();
    if kind == "launch" {
        return Ok(DeepLinkAction::Launch { scheme });
    }
    let name = percent_decode(raw_path, false)?;
    let path_ok =
        !raw_path.contains('\\') && !has_ctrl(&name) && name.split('/').all(|s| s != "..");
    check(path_ok, "Invalid deep link path.")?;
    let mut params = BTreeMap::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (kr, vr) = pair.split_once('=').unwrap_or((pair, ""));
        let (k, v) = (percent_decode(kr, true)?, percent_decode(vr, true)?);
        check(
            !has_ctrl(&k) && !has_ctrl(&v),
            "Control character in query.",
        )?;
        params.insert(k, v);
    }
    let (fallback, legacy_hint) = match kind.as_str() {
        "plugin" if name == "install" => {
            if let Some(cat) = params.get("catalog") {
                let c = cat.trim();
                check(is_valid_catalog_name(c), "Invalid catalog plugin name.")?;
                return Ok(DeepLinkAction::PluginCatalogInstall {
                    scheme,
                    name: c.into(),
                });
            }
            (None, None)
        }
        "plugin-agent" => (Some(name.as_str()), Some(PluginInstallLegacyHint::Agent)),
        "plugin-desktop" => (Some(name.as_str()), Some(PluginInstallLegacyHint::Desktop)),
        _ => return Ok(DeepLinkAction::Ignore),
    };
    let get = |k| params.get(k).and_then(|s| non_empty(s));
    let raw = get("repo")
        .or_else(|| get("identifier"))
        .or_else(|| fallback.and_then(non_empty));
    let mut spec = parse_and_validate_repo_spec(raw.ok_or("Missing repo parameter.")?)?;
    if let Some(r) = get("ref") {
        let r = validate_git_ref(r)?;
        check(
            spec.git_ref.as_deref().is_none_or(|p| p == r),
            "Conflicting ref.",
        )?;
        spec.git_ref = Some(r);
    }
    if let Some(s) = get("subpath") {
        let s = validate_subpath(s)?;
        check(
            spec.subpath.as_deref().is_none_or(|p| p == s),
            "Conflicting subpath.",
        )?;
        spec.subpath = Some(s);
    }
    let id_fn = |id: &str| validate_plugin_id(id).map(|()| id.to_owned());
    let plugin_id = get("id")
        .map(id_fn)
        .transpose()
        .map_err(|e| e.to_string())?;
    let is_on =
        |v: &str| v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes");
    let (enable, force) = (
        get("enable").is_none_or(is_on),
        get("force").is_some_and(is_on),
    );
    Ok(DeepLinkAction::PluginInstall {
        scheme,
        spec,
        plugin_id,
        enable,
        force,
        legacy_hint,
    })
}

fn percent_decode(input: &str, plus_as_space: bool) -> Result<String, String> {
    let (b, mut out, mut i) = (input.as_bytes(), Vec::with_capacity(input.len()), 0);
    let nib = |j| {
        b.get(j)
            .and_then(|&x| (x as char).to_digit(16))
            .map(|d| d as u8)
    };
    while i < b.len() {
        if b[i] == b'+' && plus_as_space {
            out.push(b' ');
            i += 1;
        } else if b[i] == b'%' {
            let (Some(h), Some(l)) = (nib(i + 1), nib(i + 2)) else {
                return Err("Malformed percent-encoding.".into());
            };
            out.push((h << 4) | l);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "Invalid UTF-8 in deep link.".into())
}

/// Probes a GitHub plugin repository using `fetcher` (matching Electron's `probePluginRepo`).
pub fn probe_plugin_repo(
    fetcher: &dyn RepoFetcher,
    id: &str,
    pin: Option<&str>,
) -> PluginProbeResult {
    let (spec, pr, _g, sha, _) = match fs_ops::fetch_ctx(fetcher, id, pin, "hermes-plugin-probe-") {
        Ok(v) => v,
        Err((true, m)) => {
            return PluginProbeResult::err(&format!("Pinned commit unavailable: {m}"));
        }
        Err((false, m)) => return PluginProbeResult::err(&m),
    };
    let det = detect_plugin_components(&pr);
    if !det.agent && !det.desktop {
        return PluginProbeResult::err("No plugin artifacts found in this repository.");
    }
    let agent_name = det
        .agent
        .then(|| det.agent_name.unwrap_or_else(|| spec.repo.clone()));
    let desktop_name = det.desktop.then(|| spec.default_folder_name().into());
    let caps = if det.agent {
        fs_ops::declared_capabilities(&pr)
    } else {
        Some(Vec::new())
    };
    PluginProbeResult {
        ok: true,
        agent: det.agent,
        desktop: det.desktop,
        agent_name,
        desktop_name,
        sha: Some(sha),
        declared_capabilities: caps,
        error: None,
    }
}

/// Installs a desktop plugin (or unified package's desktop half) using `fetcher`.
pub fn install_desktop_plugin(
    fetcher: &dyn RepoFetcher,
    id: &str,
    root: &Path,
    opts: &DesktopPluginInstallOptions,
) -> DesktopPluginInstallResult {
    let pin = opts.sha.as_deref();
    let (spec, pr, _g, sha, rev) =
        match fs_ops::fetch_ctx(fetcher, id, pin, "hermes-plugin-install-") {
            Ok(v) => v,
            Err((mv, m)) => {
                let mut r = DesktopPluginInstallResult::err(&m);
                r.source_moved = mv;
                return r;
            }
        };
    if fs_ops::has_symlinked_desktop_dir(&pr) {
        return DesktopPluginInstallResult::err("desktop plugin folder is a symbolic link.");
    }
    let det = detect_plugin_components(&pr);
    let Some(sub) = det.desktop_source_subdir else {
        return DesktopPluginInstallResult::err("No desktop plugin.js found in this repository.");
    };
    let (skip_root, src) = (sub == ".", if sub == "." { pr } else { pr.join(&sub) });
    let an = det.agent_name.as_deref().filter(|_| det.agent);
    let name = strip_like_python(an.unwrap_or_else(|| spec.default_folder_name())).to_owned();
    let cat = opts
        .catalog_name
        .as_deref()
        .map(str::trim)
        .filter(|s| is_valid_catalog_name(s));
    let mk_origin = |c: &str| PluginOriginRecord {
        catalog_name: c.into(),
        repo: spec.git_url.clone(),
        sha: sha.clone(),
        pin: rev.clone().filter(|p| *p != sha),
    };
    let origin = (!det.agent).then_some(cat).flatten().map(mk_origin);
    let mtime = fs::symlink_metadata(src.join(PLUGIN_ENTRY_FILE))
        .ok()
        .and_then(|m| m.modified().ok()?.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0);
    let marker = if det.agent {
        let j = json!({"package":name,"source":root.join(&name).to_string_lossy(),"sourceMtimeMs":mtime,"repo":spec.git_url,"sha":sha});
        match pretty_json(&j) {
            Ok(s) => Some(s),
            Err(e) => return DesktopPluginInstallResult::err(&e),
        }
    } else {
        None
    };
    let plan = fs_ops::PublishPlan {
        origin: origin.as_ref(),
        marker,
        force: opts.force,
        skip_root,
        replace_unified: det.agent,
    };
    match fs_ops::install_tree(root, &src, &name, plan) {
        Ok(p) => {
            let path = Some(p.to_string_lossy().into());
            DesktopPluginInstallResult {
                ok: true,
                plugin_name: Some(name),
                path,
                ..Default::default()
            }
        }
        Err(e @ PluginInstallError::AlreadyExists(_)) => {
            let mut r = DesktopPluginInstallResult::err(&e.to_string());
            r.exists = true;
            r
        }
        Err(e) => DesktopPluginInstallResult::err(&e.to_string()),
    }
}

fn bridge_args(args: &[Value]) -> (Option<&Map<String, Value>>, &str) {
    let p = args.first().and_then(Value::as_object);
    let id = p.and_then(|o| obj_str(o, "identifier").or_else(|| obj_str(o, "repo")));
    (p, id.map(str::trim).unwrap_or(""))
}
fn default_fetcher() -> Option<GitRepoFetcher> {
    let git_bin = resolve_git_binary()?;
    Some(GitRepoFetcher {
        git_bin,
        timeout: Duration::from_secs(GIT_TIMEOUT_SECS),
    })
}
/// Bridge JSON entrypoint for `window.hermesDesktop.probePluginRepo(payload)`.
pub fn handle_probe_bridge_call(args: &[Value]) -> Value {
    let (p, id) = bridge_args(args);
    if id.is_empty() {
        return json!({"ok":false,"error":"identifier is required","agent":false,"desktop":false,"warnings":[]});
    }
    let Some(f) = default_fetcher() else {
        return PluginProbeResult::err("git is not available").to_json();
    };
    probe_plugin_repo(&f, id, p.and_then(|o| obj_str(o, "ref"))).to_json()
}
/// Bridge JSON entrypoint for `window.hermesDesktop.installDesktopPlugin(payload)`.
pub fn handle_install_bridge_call(args: &[Value], plugins_root: &Path) -> Value {
    let (p, id) = bridge_args(args);
    if id.is_empty() {
        return json!({"ok":false,"error":"identifier is required"});
    }
    let Some(f) = default_fetcher() else {
        return DesktopPluginInstallResult::err("git is not available").to_json();
    };
    let force = p.and_then(|o| o.get("force")?.as_bool()).unwrap_or(false);
    let sha = p.and_then(|o| obj_str(o, "sha")).map(str::to_owned);
    let catalog_name = p.and_then(|o| obj_str(o, "catalogName")).map(str::to_owned);
    let opts = DesktopPluginInstallOptions {
        force,
        sha,
        catalog_name,
    };
    install_desktop_plugin(&f, id, plugins_root, &opts).to_json()
}

#[cfg(test)]
#[path = "bridge_ops_plugin_install_tests.rs"]
mod tests;
