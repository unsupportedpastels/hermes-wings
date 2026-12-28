//! Unified-package desktop-half migration, materialization, and reconciliation.
//!
//! Mirrors `apps/desktop/electron/desktop-plugins-root.ts` and
//! `apps/desktop/electron/desktop-half-tree.ts`:
//! - One-time lift of `profiles/<name>/desktop-plugins/<id>` into `<app_root>`.
//! - Content-equality `copy_holds` (file set, sizes, chunked bytes, links; no
//!   clock trust).
//! - 64 MiB tree cap (`DESKTOP_TREE_MAX_BYTES`), symlink rejection for installed
//!   and root-layout halves, staged replacement via `.<name>.staging-*`,
//!   `.hermes-package.json` marker, and skipping launched profiles.

use super::{
    DESKTOP_PLUGINS_DIR, PACKAGE_MARKER, PLUGIN_ENTRY_FILE, remove_entry_nofollow, with_root_lock,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[path = "bridge_ops_plugins_tree.rs"]
mod tree;
pub use tree::DESKTOP_TREE_MAX_BYTES;
use tree::{copy_holds, publish_desktop_tree, same_bytes_following, unique_suffix};

const MAX_MARKER_BYTES: u64 = 64 * 1024;
pub(super) const PROFILES_RUN_ELSEWHERE_DIR: &str = "profiles_run_elsewhere";
const DESKTOP_SOURCE_DIRS: &[&str] = &[".", "desktop"];
const MANIFEST_FILES: &[&str] = &["plugin.yaml", "plugin.yml", "plugin.json"];

/// Metadata stored in `.hermes-package.json` beside a materialized desktop half.
#[derive(Clone, Debug, PartialEq)]
pub struct DesktopHalfMarker {
    pub package: String,
    pub source: String,
    pub source_mtime_ms: f64,
    pub has_valid_mtime: bool,
    pub linked: bool,
    pub repo: Option<String>,
    pub sha: Option<String>,
    pub catalog_name: Option<String>,
    pub version: Option<String>,
}

/// A unified package whose desktop half was refused during reconciliation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusedDesktopHalf {
    pub name: String,
    pub profile: String,
    pub reason: String,
}

/// Result of a desktop-half reconciliation or adoption pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopReconcileReport {
    pub published: Vec<String>,
    pub refused: Vec<RefusedDesktopHalf>,
}

impl DesktopReconcileReport {
    /// Serializes the report to `{ published, refused }`.
    pub fn to_json(&self) -> Value {
        let refused: Vec<Value> = self
            .refused
            .iter()
            .map(|r| json!({ "name": r.name, "profile": r.profile, "reason": r.reason }))
            .collect();
        json!({ "published": self.published, "refused": refused })
    }
}

fn read_small_text(path: &Path, max_bytes: u64) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0).min(8 * 1024));
    file.take(max_bytes + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > max_bytes {
        return None;
    }
    let text = String::from_utf8(buf).ok()?;
    Some(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
}

fn opt_non_empty(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Reads `.hermes-package.json` inside `dir` when present and valid.
pub(crate) fn read_marker(dir: &Path) -> Option<DesktopHalfMarker> {
    let raw = read_small_text(&dir.join(PACKAGE_MARKER), MAX_MARKER_BYTES)?;
    let parsed: Value = serde_json::from_str(&raw).ok()?;
    let obj = parsed.as_object()?;
    let package = opt_non_empty(obj, "package")?;
    let source = opt_non_empty(obj, "source")?;
    let mtime_val = obj.get("sourceMtimeMs").and_then(Value::as_f64);
    Some(DesktopHalfMarker {
        package,
        source,
        source_mtime_ms: mtime_val.unwrap_or(0.0),
        has_valid_mtime: mtime_val.is_some_and(f64::is_finite),
        linked: obj.get("linked").and_then(Value::as_bool).unwrap_or(false),
        repo: opt_non_empty(obj, "repo"),
        sha: opt_non_empty(obj, "sha"),
        catalog_name: opt_non_empty(obj, "catalogName"),
        version: opt_non_empty(obj, "version"),
    })
}

pub(super) fn write_marker(dir: &Path, marker: &DesktopHalfMarker) -> Result<(), String> {
    let mut map = Map::new();
    map.insert("package".into(), Value::String(marker.package.clone()));
    map.insert("source".into(), Value::String(marker.source.clone()));
    map.insert("sourceMtimeMs".into(), json!(marker.source_mtime_ms));
    if marker.linked {
        map.insert("linked".into(), Value::Bool(true));
    }
    if let Some(ref c) = marker.catalog_name {
        map.insert("catalogName".into(), Value::String(c.clone()));
    }
    if let Some(ref r) = marker.repo {
        map.insert("repo".into(), Value::String(r.clone()));
    }
    if let Some(ref s) = marker.sha {
        map.insert("sha".into(), Value::String(s.clone()));
    }
    if let Some(ref v) = marker.version {
        map.insert("version".into(), Value::String(v.clone()));
    }
    let mut bytes = serde_json::to_vec_pretty(&Value::Object(map))
        .map_err(|e| format!("failed to serialize marker: {e}"))?;
    bytes.push(b'\n');
    let dest = dir.join(PACKAGE_MARKER);
    if fs::symlink_metadata(&dest).is_ok_and(|m| m.file_type().is_symlink()) {
        let _ = remove_entry_nofollow(&dest);
    }
    let tmp = dir.join(format!(".{PACKAGE_MARKER}.{}", unique_suffix()));
    let write_res = fs::write(&tmp, &bytes).and_then(|()| fs::rename(&tmp, &dest));
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res.map_err(|e| format!("failed to write marker: {e}"))
}

fn package_origin(package_dir: &Path) -> (Option<String>, Option<String>, Option<String>) {
    if let Some(raw) = read_small_text(&package_dir.join(".hermes-catalog.json"), MAX_MARKER_BYTES)
        && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw)
        && let Some(repo) = opt_non_empty(&obj, "repo")
    {
        return (
            opt_non_empty(&obj, "catalog_name"),
            Some(repo),
            opt_non_empty(&obj, "sha"),
        );
    }
    if let Some(cfg) = read_small_text(&package_dir.join(".git").join("config"), MAX_MARKER_BYTES) {
        let mut in_origin = false;
        for line in cfg.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                in_origin = trimmed == r#"[remote "origin"]"#;
                continue;
            }
            if in_origin
                && let Some((k, v)) = trimmed.split_once('=')
                && k.trim() == "url"
                && let Some(url) = v.split_whitespace().next()
                && !url.is_empty()
            {
                return (None, Some(url.to_owned()), None);
            }
        }
    }
    (None, None, None)
}

fn parse_yaml_top_level_version(text: &str) -> Option<String> {
    for raw_line in text.lines() {
        if raw_line.starts_with([' ', '\t']) {
            continue;
        }
        let line = raw_line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(rest) = line.strip_prefix("version:") else {
            continue;
        };
        let val = rest.trim();
        let parsed = if let Some(inner) = val.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            inner.trim()
        } else if let Some(inner) = val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
            inner.trim()
        } else {
            val.split('#').next().unwrap_or("").trim()
        };
        if !parsed.is_empty() && !matches!(parsed, "null" | "~") {
            return Some(parsed.to_owned());
        }
        return None;
    }
    None
}

fn package_version(package_dir: &Path) -> Option<String> {
    for name in MANIFEST_FILES {
        let path = package_dir.join(name);
        let Some(text) = read_small_text(&path, MAX_MARKER_BYTES) else {
            if path.exists() {
                return None;
            }
            continue;
        };
        if name.ends_with(".json") {
            let parsed = serde_json::from_str::<Value>(&text).ok()?;
            return parsed
                .as_object()?
                .get("version")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        return parse_yaml_top_level_version(&text);
    }
    None
}

fn list_dirs(dir: &Path, follow_links: bool) -> Vec<String> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in read.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let is_dir = ft.is_dir()
            || (follow_links
                && ft.is_symlink()
                && fs::metadata(entry.path()).is_ok_and(|m| m.is_dir()));
        if is_dir && let Some(name) = entry.file_name().to_str() {
            names.push(name.to_owned());
        }
    }
    names.sort();
    names
}

fn is_missing(err: &io::Error) -> bool {
    matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

fn desktop_half_source(package_dir: &Path) -> Option<PathBuf> {
    for subdir in DESKTOP_SOURCE_DIRS {
        let candidate = package_dir.join(subdir);
        if fs::metadata(candidate.join(PLUGIN_ENTRY_FILE)).is_ok_and(|m| m.is_file()) {
            return Some(if *subdir == "." {
                package_dir.to_path_buf()
            } else {
                candidate
            });
        }
    }
    None
}

fn desktop_half_entry(package_dir: &Path) -> Option<(PathBuf, bool, fs::Metadata)> {
    for subdir in DESKTOP_SOURCE_DIRS {
        let root_layout = *subdir == ".";
        let source_dir = if root_layout {
            package_dir.to_path_buf()
        } else {
            package_dir.join(subdir)
        };
        match fs::metadata(source_dir.join(PLUGIN_ENTRY_FILE)) {
            Ok(meta) if meta.is_file() => return Some((source_dir, root_layout, meta)),
            Ok(_) => {}
            Err(err) if is_missing(&err) => {}
            Err(_) => return None,
        }
    }
    None
}

fn mtime_ms(meta: &fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64() * 1_000.0)
}

fn keep_current_copy(
    target: &Path,
    existing: &DesktopHalfMarker,
    marker: &DesktopHalfMarker,
    root_layout: bool,
    plain: bool,
) -> bool {
    if existing.source != marker.source
        || existing.linked != marker.linked
        || existing.version != marker.version
        || !copy_holds(Path::new(&marker.source), target, root_layout, plain)
    {
        return false;
    }
    if !existing.has_valid_mtime {
        let _ = write_marker(target, marker);
    }
    true
}

/// Copies one unified package's desktop half into `<app_root>/<package_name>/`.
///
/// Returns `Ok(Some(target))` when a copy or adoption occurred, `Ok(None)` when
/// already current, absent, or a differing user standalone folder exists.
pub fn materialize_desktop_half(
    package_dir: &Path,
    app_root: &Path,
    package_name: &str,
) -> Result<Option<PathBuf>, String> {
    let Some((source_dir, root_layout, meta)) = desktop_half_entry(package_dir) else {
        return Ok(None);
    };
    let entry = source_dir.join(PLUGIN_ENTRY_FILE);
    let target = app_root.join(package_name);
    let existing = read_marker(&target);
    let linked = fs::symlink_metadata(package_dir)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_symlink();
    let target_meta = fs::symlink_metadata(&target).ok();
    let target_is_link = target_meta
        .as_ref()
        .is_some_and(|m| m.file_type().is_symlink());
    if target_is_link && existing.is_none() {
        return Ok(None);
    }
    let (catalog_name, repo, sha) = package_origin(package_dir);
    let marker = DesktopHalfMarker {
        package: package_name.to_owned(),
        source: source_dir.to_string_lossy().into_owned(),
        source_mtime_ms: mtime_ms(&meta),
        has_valid_mtime: true,
        linked,
        repo,
        sha,
        catalog_name,
        version: package_version(package_dir),
    };
    if target_meta.is_some() {
        if existing.is_none() {
            let target_entry = target.join(PLUGIN_ENTRY_FILE);
            if fs::metadata(&target_entry).is_ok() {
                if same_bytes_following(&target_entry, &entry) {
                    write_marker(&target, &marker)?;
                    return Ok(Some(target));
                }
                return Ok(None);
            }
        }
        if let Some(ref ex) = existing
            && !target_is_link
            && keep_current_copy(&target, ex, &marker, root_layout, !linked || root_layout)
        {
            return Ok(None);
        }
    }
    let plain_within = if linked && !root_layout {
        None
    } else {
        Some(package_dir)
    };
    publish_desktop_tree(&source_dir, plain_within, &target, root_layout, &marker)?;
    Ok(Some(target))
}

fn is_valid_profile_id(id: &str) -> bool {
    let b = id.as_bytes();
    let ok = |c: &u8| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-');
    (1..=64).contains(&b.len())
        && matches!(b[0], b'a'..=b'z' | b'0'..=b'9')
        && b[1..].iter().all(ok)
}

pub(super) fn profile_runs_elsewhere(hermes_home: &Path, profile: &str) -> bool {
    let id = match profile.trim() {
        "" => "default".to_owned(),
        t => t.to_ascii_lowercase(),
    };
    if !is_valid_profile_id(&id) {
        return false;
    }
    let dir = hermes_home.join(PROFILES_RUN_ELSEWHERE_DIR);
    let ignore =
        |e: &io::Error| matches!(e.kind(), ErrorKind::NotFound | ErrorKind::PermissionDenied);
    match fs::symlink_metadata(&dir) {
        Ok(m) if m.file_type().is_dir() => {}
        Ok(_) => return true,
        Err(ref e) if ignore(e) => return false,
        Err(_) => return true,
    }
    let mut read = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(ref e) if ignore(e) => return false,
        Err(_) => return true,
    };
    let target = format!("{id}.json");
    read.any(|r| match r {
        Ok(e) => e.file_name() == target.as_str(),
        Err(_) => true,
    })
}

fn local_homes(hermes_home: &Path, is_launched: &dyn Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut homes = Vec::new();
    if !is_launched("default") {
        homes.push(hermes_home.to_path_buf());
    }
    for profile in list_dirs(&hermes_home.join("profiles"), false) {
        if !is_launched(&profile.to_ascii_lowercase()) {
            homes.push(hermes_home.join("profiles").join(profile));
        }
    }
    homes
}

/// One-time lift of `profiles/<name>/desktop-plugins/<id>` into `app_root`.
pub fn migrate_profile_scoped_desktop_plugins(
    hermes_home: &Path,
    app_root: &Path,
    is_launched: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    with_root_lock(app_root, || {
        let mut moved = Vec::new();
        for profile in list_dirs(&hermes_home.join("profiles"), false) {
            if is_launched(&profile.to_ascii_lowercase()) {
                continue;
            }
            let scoped_root = hermes_home
                .join("profiles")
                .join(&profile)
                .join(DESKTOP_PLUGINS_DIR);
            for entry in list_dirs(&scoped_root, false) {
                let from = scoped_root.join(&entry);
                let to = app_root.join(&entry);
                if fs::symlink_metadata(&to).is_ok() {
                    continue;
                }
                if fs::rename(&from, &to).is_ok() {
                    moved.push(to.to_string_lossy().into_owned());
                }
            }
            if let Ok(mut rd) = fs::read_dir(&scoped_root)
                && rd.next().is_none()
            {
                let _ = fs::remove_dir(&scoped_root);
            }
        }
        moved
    })
}

fn followed_packages(homes: &[PathBuf], app_root: &Path) -> BTreeMap<String, PathBuf> {
    let mut followed = BTreeMap::new();
    for name in list_dirs(app_root, false) {
        let Some(marker) = read_marker(&app_root.join(&name)) else {
            continue;
        };
        let marker_src = Path::new(&marker.source).components().collect::<PathBuf>();
        for home in homes {
            let pkg_dir = home.join("plugins").join(&name);
            let pkg_lex: PathBuf = pkg_dir.components().collect();
            let desk_lex: PathBuf = pkg_dir.join("desktop").components().collect();
            if (marker_src == pkg_lex || marker_src == desk_lex)
                && desktop_half_source(&pkg_dir).is_some()
            {
                followed.insert(name, pkg_dir);
                break;
            }
        }
    }
    followed
}

fn package_profile(hermes_home: &Path, package_dir: &Path) -> String {
    let Some(home) = package_dir.parent().and_then(Path::parent) else {
        return "default".to_owned();
    };
    let home_lex: PathBuf = home.components().collect();
    let root_lex: PathBuf = hermes_home.components().collect();
    if home_lex == root_lex {
        "default".to_owned()
    } else {
        home.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("default")
            .to_owned()
    }
}

fn source_gone(entry: &Path) -> bool {
    match fs::metadata(entry) {
        Ok(_) => false,
        Err(err) => is_missing(&err),
    }
}

/// Reconciles all local unified-package desktop halves and prunes removed ones.
pub fn reconcile_desktop_halves_report(
    hermes_home: &Path,
    app_root: &Path,
    is_launched: &dyn Fn(&str) -> bool,
) -> DesktopReconcileReport {
    with_root_lock(app_root, || {
        let mut touched = Vec::new();
        let mut refused = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut held: HashSet<String> = HashSet::new();
        let homes = local_homes(hermes_home, is_launched);
        let followed = followed_packages(&homes, app_root);
        let mut candidates: Vec<(String, PathBuf)> = followed
            .iter()
            .map(|(n, p)| (n.clone(), p.clone()))
            .collect();
        for home in &homes {
            let plugins_root = home.join("plugins");
            for name in list_dirs(&plugins_root, true) {
                candidates.push((name.clone(), plugins_root.join(name)));
            }
        }
        let mut tried: HashSet<PathBuf> = HashSet::new();
        let mut refused_seen_map: HashMap<String, Vec<RefusedDesktopHalf>> = HashMap::new();
        for (name, pkg_dir) in candidates {
            if seen.contains(&name) || held.contains(&name) || !tried.insert(pkg_dir.clone()) {
                continue;
            }
            match materialize_desktop_half(&pkg_dir, app_root, &name) {
                Ok(result) => {
                    if result.is_some() || desktop_half_source(&pkg_dir).is_some() {
                        seen.insert(name);
                    }
                    if let Some(path) = result {
                        touched.push(path.to_string_lossy().into_owned());
                    }
                }
                Err(reason) => {
                    refused_seen_map
                        .entry(name.clone())
                        .or_default()
                        .push(RefusedDesktopHalf {
                            name: name.clone(),
                            profile: package_profile(hermes_home, &pkg_dir),
                            reason,
                        });
                    if followed.get(&name).is_some_and(|p| p == &pkg_dir) {
                        held.insert(name);
                    }
                }
            }
        }
        for name in list_dirs(app_root, true) {
            let dir = app_root.join(&name);
            let Some(marker) = read_marker(&dir) else {
                continue;
            };
            if source_gone(&Path::new(&marker.source).join(PLUGIN_ENTRY_FILE))
                && remove_entry_nofollow(&dir).is_ok()
            {
                touched.push(dir.to_string_lossy().into_owned());
            }
        }
        let mut ordered_names: BTreeSet<String> = refused_seen_map.keys().cloned().collect();
        for name in ordered_names.split_off("") {
            if !seen.contains(&name)
                && let Some(items) = refused_seen_map.remove(&name)
            {
                refused.extend(items);
            }
        }
        DesktopReconcileReport {
            published: touched,
            refused,
        }
    })
}

/// Convenience wrapper returning only the touched folder paths.
pub fn reconcile_unified_desktop_halves(
    hermes_home: &Path,
    app_root: &Path,
    is_launched: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    reconcile_desktop_halves_report(hermes_home, app_root, is_launched).published
}

pub(super) fn is_plain_part_for(part: &str, windows: bool) -> bool {
    super::is_single_segment_for(part, windows)
}

fn is_plain_part(part: &str) -> bool {
    is_plain_part_for(part, cfg!(windows))
}

/// Adopts `profile`'s installed desktop half of `name` into `app_root`.
pub fn adopt_desktop_half(
    hermes_home: &Path,
    app_root: &Path,
    profile: &str,
    name: &str,
    is_launched: &dyn Fn(&str) -> bool,
) -> Result<DesktopReconcileReport, String> {
    with_root_lock(app_root, || {
        if !is_plain_part(name) || !is_plain_part(profile) {
            return Err(format!("Not a plugin package: {profile}/{name}"));
        }
        let home = if profile == "default" {
            hermes_home.to_path_buf()
        } else {
            hermes_home.join("profiles").join(profile)
        };
        if !local_homes(hermes_home, is_launched).contains(&home) {
            return Err(format!("No local agent named {profile}"));
        }
        let pkg_dir = home.join("plugins").join(name);
        if desktop_half_source(&pkg_dir).is_none() {
            return Err(format!("{profile} has no desktop half of {name}"));
        }
        let published = materialize_desktop_half(&pkg_dir, app_root, name)?
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        Ok(DesktopReconcileReport {
            published,
            refused: Vec::new(),
        })
    })
}
