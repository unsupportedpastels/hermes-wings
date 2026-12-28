//! Private filesystem staging and component detection helpers for [`super`]
//! (`bridge_ops_plugin_install`).

use super::*;
use crate::upstream::bridge_ops::themes::open_regular_readonly;
use serde_json::Value;
use std::collections::{BTreeSet, hash_map::RandomState};
use std::ffi::OsStr;
use std::fs::{self, DirBuilder, Metadata, OpenOptions};
use std::hash::BuildHasher;
use std::io::{self, ErrorKind::AlreadyExists, ErrorKind::NotFound, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const COPY_BUF_BYTES: usize = 64 * 1024;
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

static NONCE_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) struct PublishPlan<'a> {
    pub(super) origin: Option<&'a PluginOriginRecord>,
    pub(super) marker: Option<String>,
    pub(super) force: bool,
    pub(super) skip_root: bool,
    pub(super) replace_unified: bool,
}

pub(super) struct TempDirGuard(pub(super) Option<PathBuf>);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = remove_entry(&path);
        }
    }
}

pub(super) type FetchedCtx = (
    PluginRepoSpec,
    PathBuf,
    TempDirGuard,
    String,
    Option<String>,
);

fn io_err(e: impl fmt::Display) -> PluginInstallError {
    PluginInstallError::Io(e.to_string())
}

/// Safely installs a standalone desktop plugin from `staged_dir` into
/// `plugins_root/<plugin_id>`, writing `.hermes-origin.json`.
pub fn install_from_staged_dir(
    plugins_root: &Path,
    staged_dir: &Path,
    plugin_id: &str,
    origin: &PluginOriginRecord,
) -> Result<PathBuf, PluginInstallError> {
    let plan = PublishPlan {
        origin: Some(origin),
        marker: None,
        force: true,
        skip_root: false,
        replace_unified: false,
    };
    install_tree(plugins_root, staged_dir, plugin_id, plan)
}

pub(super) fn install_tree(
    root: &Path,
    src: &Path,
    id: &str,
    plan: PublishPlan<'_>,
) -> Result<PathBuf, PluginInstallError> {
    use PluginInstallError as E;
    let src_err = |m: &str| E::InvalidSource(m.into());
    validate_plugin_id(id)?;
    let origin_json = plan
        .origin
        .map(PluginOriginRecord::to_json_pretty)
        .transpose();
    let origin_json = origin_json.map_err(E::InvalidOrigin)?;
    if root.as_os_str().is_empty() {
        return Err(src_err("plugins_root is required."));
    }
    match fs::symlink_metadata(root) {
        Ok(m) if is_link(&m) => return Err(E::SymlinkRejected(root.into())),
        Ok(m) if !m.is_dir() => return Err(src_err("plugins_root must be a directory.")),
        Err(e) if e.kind() == NotFound => fs::create_dir_all(root).map_err(io_err)?,
        Err(e) => return Err(io_err(e)),
        Ok(_) => {}
    }
    crate::upstream::bridge_ops::plugins::with_root_lock(root, || {
        let sm =
            fs::symlink_metadata(src).map_err(|e| E::InvalidSource(format!("staged_dir: {e}")))?;
        if is_link(&sm) {
            return Err(E::SymlinkRejected(PathBuf::from(".")));
        }
        if !sm.is_dir() {
            return Err(src_err("staged_dir must be a regular directory."));
        }
        let ep = src.join(PLUGIN_ENTRY_FILE);
        let em =
            fs::symlink_metadata(&ep).map_err(|_| src_err("staged_dir is missing plugin.js."))?;
        if is_link(&em) {
            return Err(E::SymlinkRejected(PathBuf::from(PLUGIN_ENTRY_FILE)));
        }
        if !em.is_file() {
            return Err(src_err("plugin.js must be a regular file."));
        }
        if em.len() > PLUGIN_SOURCE_MAX_BYTES {
            return Err(E::EntryTooLarge {
                bytes: em.len(),
                limit: PLUGIN_SOURCE_MAX_BYTES,
            });
        }

        let target = root.join(id);
        let can_adopt = origin_json.is_some()
            && plan.marker.is_none()
            && !plan.force
            && is_plain_dir(&target)
            && fs::symlink_metadata(target.join(PACKAGE_MARKER)).is_err();
        if can_adopt && same_regular_file(&target.join(PLUGIN_ENTRY_FILE), &ep) {
            let op = target.join(INSTALL_ORIGIN);
            let _ = remove_entry(&op);
            if let Some(body) = &origin_json {
                write_new_file(&op, body.as_bytes())?;
            }
            return Ok(target);
        }

        let target_meta = match fs::symlink_metadata(&target) {
            Ok(m) => Some(m),
            Err(e) if e.kind() == NotFound => None,
            Err(e) => return Err(io_err(e)),
        };
        if let Some(m) = &target_meta {
            let uni = m.is_dir()
                && !is_link(m)
                && fs::symlink_metadata(target.join(PACKAGE_MARKER)).is_ok();
            if uni && !plan.replace_unified {
                return Err(E::UnifiedHalfProtected(id.into()));
            }
            if !plan.force {
                return Err(E::AlreadyExists(id.into()));
            }
        }

        let (staging, mut staging_guard) = create_unique_dir(root, &format!(".{id}.staging-"))?;
        let (copied, saw_entry) = copy_plain_tree(src, &staging, plan.skip_root)?;
        if !saw_entry {
            return Err(src_err("staged_dir is missing plugin.js."));
        }
        let sidecar = plan
            .marker
            .map(|b| (PACKAGE_MARKER, b))
            .or_else(|| origin_json.map(|b| (INSTALL_ORIGIN, b)));
        if let Some((filename, body)) = sidecar {
            let bytes = copied.saturating_add(body.len() as u64);
            if bytes > DESKTOP_TREE_MAX_BYTES {
                return Err(E::TreeTooLarge {
                    bytes,
                    limit: DESKTOP_TREE_MAX_BYTES,
                });
            }
            write_new_file(&staging.join(filename), body.as_bytes())?;
        }
        let backup = unique_absent_sibling(root, &format!(".{id}.backup-"))?;
        swap_staged_dir_with(&staging, &target, &backup, target_meta.is_some(), |a, b| {
            fs::rename(a, b)
        })?;
        staging_guard.0 = None;
        let _ = remove_entry(&backup);
        Ok(target)
    })
}

fn copy_plain_tree(
    src: &Path,
    dst: &Path,
    skip_root: bool,
) -> Result<(u64, bool), PluginInstallError> {
    let mut stack = vec![(PathBuf::new(), 0usize)];
    let (mut files, mut copied, mut saw_entry) = (0usize, 0u64, false);
    while let Some((rel_dir, depth)) = stack.pop() {
        let abs = if rel_dir.as_os_str().is_empty() {
            src.to_path_buf()
        } else {
            src.join(&rel_dir)
        };
        let mut entries: Vec<_> = fs::read_dir(&abs)
            .map_err(io_err)?
            .collect::<Result<_, _>>()
            .map_err(io_err)?;
        entries.sort_by_key(|e| e.file_name());
        for ent in entries {
            let nm = ent.file_name();
            let ns = nm.to_string_lossy();
            let skip_git = skip_root && matches!(ns.as_ref(), ".git" | "__pycache__");
            if skip_git || (depth == 0 && matches!(ns.as_ref(), PACKAGE_MARKER | INSTALL_ORIGIN)) {
                continue;
            }
            let rel = if rel_dir.as_os_str().is_empty() {
                PathBuf::from(&nm)
            } else {
                rel_dir.join(&nm)
            };
            let meta = fs::symlink_metadata(ent.path()).map_err(io_err)?;
            if is_link(&meta) {
                return Err(PluginInstallError::SymlinkRejected(rel));
            }
            if meta.is_dir() {
                if depth >= MAX_PLUGIN_DIR_DEPTH {
                    return Err(PluginInstallError::InvalidSource(
                        "directory depth exceeded.".into(),
                    ));
                }
                DirBuilder::new().create(dst.join(&rel)).map_err(io_err)?;
                stack.push((rel, depth + 1));
            } else if meta.is_file() {
                files += 1;
                if files > MAX_PLUGIN_FILES {
                    return Err(PluginInstallError::TooManyFiles {
                        count: files,
                        limit: MAX_PLUGIN_FILES,
                    });
                }
                let next = copied.saturating_add(meta.len());
                if next > DESKTOP_TREE_MAX_BYTES {
                    return Err(PluginInstallError::TreeTooLarge {
                        bytes: next,
                        limit: DESKTOP_TREE_MAX_BYTES,
                    });
                }
                let is_entry = rel == Path::new(PLUGIN_ENTRY_FILE);
                copied += copy_regular_file(&ent.path(), &dst.join(&rel), is_entry, copied)?;
                saw_entry |= is_entry;
            } else {
                return Err(PluginInstallError::InvalidSource(
                    "plugin tree contains a non-regular file.".into(),
                ));
            }
        }
    }
    Ok((copied, saw_entry))
}

fn copy_regular_file(
    src: &Path,
    dst: &Path,
    is_entry: bool,
    prior: u64,
) -> Result<u64, PluginInstallError> {
    let (mut reader, _) = open_regular_readonly(src).map_err(io_err)?;
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(io_err)?;
    let (mut buf, mut total) = ([0u8; COPY_BUF_BYTES], 0u64);
    loop {
        let n = reader.read(&mut buf).map_err(io_err)?;
        if n == 0 {
            return Ok(total);
        }
        total += n as u64;
        if is_entry && total > PLUGIN_SOURCE_MAX_BYTES {
            return Err(PluginInstallError::EntryTooLarge {
                bytes: total,
                limit: PLUGIN_SOURCE_MAX_BYTES,
            });
        }
        let sum = prior.saturating_add(total);
        if sum > DESKTOP_TREE_MAX_BYTES {
            return Err(PluginInstallError::TreeTooLarge {
                bytes: sum,
                limit: DESKTOP_TREE_MAX_BYTES,
            });
        }
        writer.write_all(&buf[..n]).map_err(io_err)?;
    }
}

fn write_new_file(path: &Path, body: &[u8]) -> Result<(), PluginInstallError> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut f| f.write_all(body))
        .map_err(io_err)
}

pub(super) fn swap_staged_dir_with<F: FnMut(&Path, &Path) -> io::Result<()>>(
    staging: &Path,
    target: &Path,
    backup: &Path,
    had_target: bool,
    mut rename_fn: F,
) -> Result<(), PluginInstallError> {
    if !had_target {
        return rename_fn(staging, target).map_err(io_err);
    }
    rename_fn(target, backup).map_err(io_err)?;
    if let Err(err) = rename_fn(staging, target) {
        let _ = rename_fn(backup, target);
        return Err(io_err(format!(
            "replace failed (restored previous copy): {err}"
        )));
    }
    Ok(())
}
fn same_regular_file(a: &Path, b: &Path) -> bool {
    let pair = (open_regular_readonly(a), open_regular_readonly(b));
    let (Ok((mut fa, la)), Ok((mut fb, lb))) = pair else {
        return false;
    };
    if la != lb || la > PLUGIN_SOURCE_MAX_BYTES {
        return false;
    }
    let (mut ba, mut bb) = (vec![0u8; la as usize], vec![0u8; lb as usize]);
    fa.read_exact(&mut ba).is_ok() && fb.read_exact(&mut bb).is_ok() && ba == bb
}
fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink() || meta.file_attributes() & 0x0400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}
fn is_plain_file(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| !is_link(&m) && m.is_file())
}
fn is_plain_dir(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| !is_link(&m) && m.is_dir())
}
pub(super) fn has_symlinked_desktop_dir(plugin_root: &Path) -> bool {
    !is_plain_file(&plugin_root.join(PLUGIN_ENTRY_FILE))
        && fs::symlink_metadata(plugin_root.join("desktop")).is_ok_and(|m| is_link(&m))
}
pub(super) fn next_nonce() -> String {
    let (seq, pid) = (NONCE_SEQ.fetch_add(1, Relaxed), std::process::id());
    let h = RandomState::new().hash_one((pid, seq));
    format!("{pid:x}-{seq:x}-{h:016x}")
}
fn create_unique_dir(
    parent: &Path,
    prefix: &str,
) -> Result<(PathBuf, TempDirGuard), PluginInstallError> {
    for _ in 0..16 {
        let cand = parent.join(format!("{prefix}{}", next_nonce()));
        match fs::create_dir(&cand) {
            Ok(()) => return Ok((cand.clone(), TempDirGuard(Some(cand)))),
            Err(e) if e.kind() == AlreadyExists => continue,
            Err(e) => return Err(io_err(e)),
        }
    }
    Err(io_err("failed to allocate staging directory."))
}
fn unique_absent_sibling(parent: &Path, prefix: &str) -> Result<PathBuf, PluginInstallError> {
    for _ in 0..16 {
        let cand = parent.join(format!("{prefix}{}", next_nonce()));
        if matches!(fs::symlink_metadata(&cand), Err(e) if e.kind() == NotFound) {
            return Ok(cand);
        }
    }
    Err(io_err("failed to allocate backup path."))
}
fn remove_entry(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() && !is_link(&m) => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == NotFound => Ok(()),
        Err(e) => Err(e),
    }
}
fn read_manifest(path: &Path) -> Option<String> {
    let (file, len) = open_regular_readonly(path).ok()?;
    if len > MAX_MANIFEST_BYTES {
        return None;
    }
    let mut buf = Vec::with_capacity(len as usize);
    file.take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut buf)
        .ok()?;
    (buf.len() as u64 <= MAX_MANIFEST_BYTES)
        .then(|| String::from_utf8(buf).ok())
        .flatten()
}
fn find_yaml(root: &Path) -> Option<PathBuf> {
    ["plugin.yaml", "plugin.yml"]
        .into_iter()
        .map(|n| root.join(n))
        .find(|p| is_plain_file(p))
}
fn unquote_yaml(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .or_else(|| s.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
        .unwrap_or(s)
}

fn strip_yaml_comment(s: &str) -> &str {
    let mut quote = None;
    for (i, ch) in s.char_indices() {
        match (quote, ch) {
            (None, '"' | '\'') => quote = Some(ch),
            (Some(q), c) if q == c => quote = None,
            (None, '#') => return &s[..i],
            _ => {}
        }
    }
    s
}

fn is_yaml_block_cont(line: &str) -> bool {
    let trimmed = line.trim();
    let zero_seq = (line == "-" || line.starts_with("- ") || line.starts_with("-\t"))
        && !line.starts_with("---");
    trimmed.is_empty() || trimmed.starts_with('#') || line.starts_with([' ', '\t']) || zero_seq
}

fn yaml_field<'a>(raw: &'a str, key: &str) -> Option<(&'a str, Vec<&'a str>)> {
    let lines: Vec<&str> = raw.trim_start_matches('\u{feff}').lines().collect();
    let idx = lines.iter().position(|l| l.starts_with(key))?;
    let inline = strip_yaml_comment(&lines[idx][key.len()..]).trim();
    let block = lines[idx + 1..]
        .iter()
        .copied()
        .take_while(|n| is_yaml_block_cont(n))
        .filter_map(|n| non_empty(strip_yaml_comment(n)))
        .collect();
    Some((inline, block))
}

/// Detects agent and desktop halves inside `plugin_root` without following symlinks.
pub fn detect_plugin_components(plugin_root: &Path) -> PluginComponentDetection {
    let (yp, jp) = (find_yaml(plugin_root), plugin_root.join("plugin.json"));
    let yt = yp.as_deref().and_then(read_manifest);
    let loc_ok = |(inl, blk): (&str, Vec<&str>)| {
        if !inl.is_empty() {
            !matches!(
                inl,
                "[]" | "{}" | "null" | "Null" | "NULL" | "~" | "false" | "False" | "\"\"" | "''"
            )
        } else {
            blk.iter().any(|t| t.starts_with('-') || t.contains(':'))
        }
    };
    let has_loc = is_plain_dir(&plugin_root.join("locales"))
        && yt
            .as_deref()
            .and_then(|r| yaml_field(r, "provides_locales:"))
            .is_some_and(loc_ok);
    let has_py = is_plain_file(&plugin_root.join("__init__.py"))
        || is_plain_file(&plugin_root.join("dashboard").join("manifest.json"));
    let agent = (yp.is_some() && (has_py || has_loc)) || is_plain_file(&jp);
    let fallback = || {
        plugin_root
            .file_name()
            .and_then(OsStr::to_str)
            .map(str::to_owned)
    };
    let agent_name = agent
        .then(|| {
            if yp.is_some() {
                yt.as_deref()
                    .and_then(|r| yaml_field(r, "name:"))
                    .and_then(|(v, _)| non_empty(unquote_yaml(v)))
                    .map(str::to_owned)
                    .or_else(fallback)
            } else {
                read_manifest(&jp)
                    .and_then(|r| serde_json::from_str::<Value>(&r).ok())
                    .and_then(|v| v.get("name")?.as_str().map(str::to_owned))
                    .filter(|s| !s.is_empty())
                    .or_else(fallback)
            }
        })
        .flatten();
    let dsub = if is_plain_file(&plugin_root.join(PLUGIN_ENTRY_FILE)) {
        Some(".".into())
    } else if is_plain_dir(&plugin_root.join("desktop"))
        && is_plain_file(&plugin_root.join("desktop").join(PLUGIN_ENTRY_FILE))
    {
        Some("desktop".into())
    } else {
        None
    };
    PluginComponentDetection {
        agent,
        desktop: dsub.is_some(),
        agent_name,
        desktop_source_subdir: dsub,
    }
}

fn strip_yaml_comment_strict(s: &str) -> Option<&str> {
    let (mut quote, mut escaped, mut prev_ws) = (None, false, true);
    for (i, ch) in s.char_indices() {
        match quote {
            Some('"') if escaped => escaped = false,
            Some('"') if ch == '\\' => escaped = true,
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '#' && prev_ws => return Some(&s[..i]),
            None => {}
        }
        prev_ws = ch == ' ' || ch == '\t';
    }
    (quote.is_none() && !escaped).then_some(s)
}

fn looks_like_yaml_key(s: &str, key: &str) -> bool {
    let rest = s
        .strip_prefix(key)
        .or_else(|| {
            s.strip_prefix('"')
                .and_then(|v| v.strip_prefix(key))
                .and_then(|v| v.strip_prefix('"'))
        })
        .or_else(|| {
            s.strip_prefix('\'')
                .and_then(|v| v.strip_prefix(key))
                .and_then(|v| v.strip_prefix('\''))
        });
    rest.is_some_and(|r| r.trim_start_matches([' ', '\t']).starts_with(':'))
}

fn is_yaml_doc_marker(line: &str, marker: &str) -> bool {
    line == marker
        || line
            .strip_prefix(marker)
            .is_some_and(|r| r.starts_with([' ', '\t']))
}

fn doc_marker_has_payload(line: &str) -> bool {
    let tail = line[3..].trim_start_matches([' ', '\t']);
    !tail.is_empty() && !tail.starts_with('#')
}

fn find_capabilities_line(lines: &[&str]) -> Option<Option<usize>> {
    let (mut found, mut saw_content, mut saw_doc_end) = (None, false, false);
    for (idx, &line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if saw_doc_end {
            return None;
        }
        if is_yaml_doc_marker(line, "---") {
            if saw_content || doc_marker_has_payload(line) {
                return None;
            }
            saw_content = true;
            continue;
        }
        if is_yaml_doc_marker(line, "...") {
            if doc_marker_has_payload(line) {
                return None;
            }
            saw_doc_end = true;
            continue;
        }
        saw_content = true;
        if line.starts_with([' ', '\t']) {
            if looks_like_yaml_key(trimmed, "capabilities") {
                return None;
            }
            continue;
        }
        if line
            .strip_prefix("capabilities:")
            .is_some_and(|r| r.is_empty() || r.starts_with([' ', '\t']))
        {
            if found.is_some() {
                return None;
            }
            found = Some(idx);
            continue;
        }
        let escaped_key = trimmed
            .strip_prefix('"')
            .and_then(|r| r.split_once('"'))
            .is_some_and(|(k, r)| {
                k.contains('\\') && r.trim_start_matches([' ', '\t']).starts_with(':')
            });
        let merge_key = line
            .strip_prefix("<<")
            .is_some_and(|r| r.trim_start_matches([' ', '\t']).starts_with(':'));
        let explicit_key = line == "?" || line.starts_with("? ") || line.starts_with("?\t");
        if trimmed == "capabilities"
            || looks_like_yaml_key(trimmed, "capabilities")
            || escaped_key
            || merge_key
            || explicit_key
            || line.starts_with(['{', '&', '!', '*'])
        {
            return None;
        }
    }
    Some(found)
}

fn split_yaml_flow(inner: &str) -> Option<Vec<&str>> {
    let (mut parts, mut quote, mut escaped, mut start) = (Vec::new(), None, false, 0);
    for (i, ch) in inner.char_indices() {
        match quote {
            Some('"') if escaped => escaped = false,
            Some('"') if ch == '\\' => escaped = true,
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == ',' => {
                parts.push(&inner[start..i]);
                start = i + 1;
            }
            None => {}
        }
    }
    if quote.is_some() || escaped {
        return None;
    }
    parts.push(&inner[start..]);
    Some(parts)
}

fn parse_yaml_cap_scalar(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.starts_with(['&', '*', '!', '[', '{', '|', '>', '-', '?', ':']) {
        return None;
    }
    let val = if let Some(inner) = s.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        (!inner.contains(['"', '\\'])).then_some(inner)?
    } else if let Some(inner) = s.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
        (!inner.contains('\'')).then_some(inner)?
    } else {
        let bad = s.contains([
            '"', '\'', '[', ']', '{', '}', ',', '#', '&', '*', '!', '|', '>', '%', '@', '`',
        ]) || s.contains(": ")
            || s.contains(":\t")
            || s.ends_with(':');
        (!bad).then_some(s)?
    };
    let trimmed = val.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub(super) fn declared_capabilities(root: &Path) -> Option<Vec<String>> {
    let Some(yp) = find_yaml(root) else {
        return is_plain_file(&root.join("plugin.json")).then(Vec::new);
    };
    let text = read_manifest(&yp)?;
    let lines: Vec<&str> = text.trim_start_matches('\u{feff}').lines().collect();
    let Some(idx) = find_capabilities_line(&lines)? else {
        return Some(Vec::new());
    };
    let inl = strip_yaml_comment_strict(&lines[idx]["capabilities:".len()..])?.trim();
    let (mut blk, mut item_indent) = (Vec::new(), None);
    for &n in lines[idx + 1..]
        .iter()
        .take_while(|n| is_yaml_block_cont(n))
    {
        if n.trim().is_empty() || n.trim_start().starts_with('#') {
            continue;
        }
        if n.starts_with('\t') {
            return None;
        }
        let stripped = strip_yaml_comment_strict(n)?;
        let Some(t) = non_empty(stripped) else {
            continue;
        };
        let indent = n.len() - n.trim_start_matches(' ').len();
        if *item_indent.get_or_insert(indent) != indent {
            return None;
        }
        blk.push(t);
    }
    let mut out = BTreeSet::new();
    if inl.is_empty() {
        for t in blk {
            let item = t.strip_prefix("- ").or_else(|| t.strip_prefix("-\t"))?;
            out.insert(parse_yaml_cap_scalar(item)?);
        }
        return Some(out.into_iter().collect());
    }
    if !blk.is_empty() {
        return None;
    }
    if matches!(inl, "null" | "Null" | "NULL" | "~") {
        return Some(Vec::new());
    }
    let inner = inl
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))?
        .trim();
    if !inner.is_empty() {
        for part in split_yaml_flow(inner)? {
            out.insert(parse_yaml_cap_scalar(part)?);
        }
    }
    Some(out.into_iter().collect())
}

pub(super) fn fetch_ctx(
    fetcher: &dyn RepoFetcher,
    identifier: &str,
    pinned: Option<&str>,
    prefix: &str,
) -> Result<FetchedCtx, (bool, String)> {
    let err = |s: String| (false, s);
    let pin = match pinned {
        None => None,
        Some(r) => {
            let n = r.trim().to_ascii_lowercase();
            check(
                is_commit_sha(&n),
                "A pinned revision must be a full 40-character commit SHA.",
            )
            .map_err(err)?;
            Some(n)
        }
    };
    let spec = parse_and_validate_repo_spec(identifier).map_err(err)?;
    let (clone_root, guard) =
        create_unique_dir(&std::env::temp_dir(), prefix).map_err(|e| err(e.to_string()))?;
    let fetched = fetcher
        .fetch_repo(&spec, pin.as_deref(), &clone_root)
        .map_err(|e| match e {
            FetchError::CommitUnavailable(m) => (true, m),
            FetchError::Unavailable(m) | FetchError::Failed(m) => (false, m),
        })?;
    check(
        is_commit_sha(&fetched.head_sha),
        "Repository fetcher returned an invalid SHA.",
    )
    .map_err(err)?;
    let mut pr = clone_root;
    if let Some(sub) = &spec.subpath {
        for part in sub.split('/') {
            pr.push(part);
            let m = fs::symlink_metadata(&pr)
                .map_err(|_| err(format!("Plugin subdirectory '{sub}' does not exist.")))?;
            if is_link(&m) {
                return Err(err("The desktop plugin folder is a symbolic link.".into()));
            }
            if !m.is_dir() {
                return Err(err(format!(
                    "Plugin subdirectory '{sub}' is not a directory."
                )));
            }
        }
    }
    Ok((spec, pr, guard, fetched.head_sha, pin))
}
