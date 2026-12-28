//! Path confinement, protected-root, identity-overlap, and sensitive-name guards
//! for [`super`] (`ctx.files`), mirroring `plugin-files-guards.ts`.
use super::{PluginFileGrantsStore, Res, ensure, err, map_io};
use std::fs;
use std::io::ErrorKind;
use std::iter;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use wings_webview::policy::{FileScopeContext, sensitive_file_block_reason};

const REL_PATH_MAX: usize = 1024;
const SEGMENT_MAX: usize = 255;
const SYS_ROOTS: [&str; 3] = ["/proc", "/sys", "/dev"];
const SENSITIVE_DIRS: [&str; 3] = [".aws", ".gnupg", ".ssh"];
const WSL_SYS_DIRS: [&str; 5] = ["dev", "mnt", "proc", "run", "sys"];
const LOOPBACK_HOSTS: [&str; 4] = ["localhost", "::1", "[::1]", "0--1.ipv6-literal.net"];
#[cfg(target_os = "linux")]
const PSEUDO_FS: &str =
    "proc|sysfs|debugfs|tracefs|securityfs|cgroup|cgroup2|bpf|efivarfs|configfs|pstore|selinuxfs";

pub(super) fn resolve_best(path: &Path) -> PathBuf {
    if let Ok(real) = fs::canonicalize(path) {
        return real;
    }
    let (mut tail, mut cur) = (Vec::new(), path);
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        if let Ok(mut real) = fs::canonicalize(parent) {
            tail.into_iter().rev().for_each(|s| real.push(s));
            return real;
        }
        cur = parent;
    }
    path.to_path_buf()
}
pub(super) fn dedup_paths(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in paths {
        if !p.as_os_str().is_empty() && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}
pub(super) fn sys_roots() -> Vec<PathBuf> {
    if cfg!(windows) {
        Vec::new()
    } else {
        SYS_ROOTS
            .iter()
            .map(|r| resolve_best(Path::new(r)))
            .collect()
    }
}
pub(super) fn effective_protected(store: &PluginFileGrantsStore) -> Vec<PathBuf> {
    let base = store
        .protected_roots
        .iter()
        .cloned()
        .chain(iter::once(store.config_dir.clone()));
    dedup_paths(base.map(|p| resolve_best(&p)).chain(sys_roots()))
}
pub(super) fn inside_loose(child: &Path, parent: &Path) -> bool {
    if child.starts_with(parent) {
        return true;
    }
    if !(cfg!(windows) || cfg!(target_os = "macos")) {
        return false;
    }
    let norm = |p: &Path| p.to_string_lossy().replace('\\', "/").to_lowercase();
    let (c, p) = (norm(child), norm(parent));
    let pt = p.trim_end_matches('/');
    if pt.is_empty() {
        c.starts_with('/')
    } else {
        c == pt || c.strip_prefix(pt).is_some_and(|r| r.starts_with('/'))
    }
}
fn is_win_drive_or_unc(raw: &str) -> bool {
    let b = raw.as_bytes();
    raw.starts_with("\\\\")
        || raw.starts_with("//")
        || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}
pub(super) fn is_win_reserved(seg: &str) -> bool {
    let s = seg.split('.').next().unwrap_or(seg).to_lowercase();
    let dev = matches!(
        s.as_str(),
        "con" | "prn" | "aux" | "nul" | "conin$" | "conout$" | "clock$"
    );
    dev || s
        .strip_prefix("com")
        .or_else(|| s.strip_prefix("lpt"))
        .is_some_and(|r| {
            matches!(r, "¹" | "²" | "³") || (r.len() == 1 && r.as_bytes()[0].is_ascii_digit())
        })
}
pub(super) fn is_wsl_or_loopback(candidate: &Path) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let lo = candidate.to_string_lossy().to_lowercase();
    if let Some(r) = lo
        .strip_prefix("\\\\wsl.localhost\\")
        .or_else(|| lo.strip_prefix("\\\\wsl$\\"))
    {
        let p: Vec<_> = r.split('\\').filter(|s| !s.is_empty()).skip(1).collect();
        let home = p.is_empty()
            || (p.len() == 1 && matches!(p[0], "home" | "root"))
            || (p.len() == 2 && p[0] == "home");
        return home
            || p.first().is_some_and(|s| WSL_SYS_DIRS.contains(s))
            || p.contains(&".hermes");
    }
    if lo.starts_with("\\\\.\\") {
        return true;
    }
    if let Some(a) = lo.strip_prefix("\\\\?\\")
        && !a.starts_with("unc\\")
    {
        let b = a.as_bytes();
        return !(b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\');
    }
    let host = lo
        .strip_prefix("\\\\?\\unc\\")
        .or_else(|| lo.strip_prefix("\\\\"))
        .and_then(|r| r.split('\\').next());
    host.map(|h| h.split('@').next().unwrap_or(h))
        .is_some_and(|h| LOOPBACK_HOSTS.contains(&h) || h.starts_with("127."))
}
pub(super) fn on_pseudo_fs(target: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(m) = fs::read_to_string("/proc/self/mountinfo") else {
            return false;
        };
        let mut best: Option<(usize, &str)> = None;
        for line in m.lines() {
            if let Some((pre, post)) = line.split_once(" - ")
                && let (Some(mp), Some(ft)) = (pre.split(' ').nth(4), post.split(' ').next())
                && target.starts_with(Path::new(mp))
                && best.is_none_or(|(n, _)| mp.len() > n)
            {
                best = Some((mp.len(), ft));
            }
        }
        best.is_some_and(|(_, ft)| PSEUDO_FS.split('|').any(|k| k == ft))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = target;
        false
    }
}
#[cfg(unix)]
fn file_id(p: &Path) -> Option<(u64, u64)> {
    fs::metadata(p).ok().map(|m| (m.dev(), m.ino()))
}
#[cfg(unix)]
fn has_ancestor_id(mut cur: &Path, stop: Option<&Path>, ids: &[(u64, u64)]) -> bool {
    loop {
        if file_id(cur).is_some_and(|id| ids.contains(&id)) {
            return true;
        }
        if stop == Some(cur) {
            return false;
        }
        match cur.parent() {
            Some(p) if p != cur => cur = p,
            _ => return false,
        }
    }
}
fn overlaps_by_id(cand: &Path, roots: &[PathBuf]) -> bool {
    #[cfg(unix)]
    {
        let rids: Vec<_> = roots.iter().filter_map(|r| file_id(r)).collect();
        has_ancestor_id(cand, None, &rids)
            || file_id(cand).is_some_and(|s| roots.iter().any(|r| has_ancestor_id(r, None, &[s])))
    }
    #[cfg(not(unix))]
    {
        let _ = (cand, roots);
        false
    }
}
pub(super) fn mounted_protected(target: &Path, root: &Path, avoid: &[PathBuf]) -> bool {
    #[cfg(unix)]
    {
        let ids: Vec<_> = avoid.iter().filter_map(|p| file_id(p)).collect();
        !ids.is_empty() && has_ancestor_id(target, Some(root), &ids)
    }
    #[cfg(not(unix))]
    {
        let _ = (target, root, avoid);
        false
    }
}
fn sensitive_reason(target: &Path, ctx: &FileScopeContext) -> Option<String> {
    let raw = target.to_string_lossy();
    let ign = |c: u32| {
        matches!(
            c,
            0x00ad
                | 0x034f
                | 0x115f..=0x1160
                | 0x17b4..=0x17b5
                | 0x180b..=0x180f
                | 0x200b..=0x200f
                | 0x202a..=0x202e
                | 0x2060..=0x206f
                | 0x3164
                | 0xfe00..=0xfe0f
                | 0xfeff
                | 0xffa0
        )
    };
    let mut folded = String::with_capacity(raw.len());
    for ch in raw.chars().filter(|c| !ign(*c as u32)) {
        match ch {
            '\u{017f}' => folded.push('s'),
            '\u{212a}' => folded.push('k'),
            _ => folded.extend(ch.to_lowercase()),
        }
    }
    if let Some(r) =
        sensitive_file_block_reason(&raw, ctx).or_else(|| sensitive_file_block_reason(&folded, ctx))
    {
        return Some(r);
    }
    let norm = folded.replace('\\', "/");
    let base = norm.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    SENSITIVE_DIRS
        .contains(&base)
        .then(|| "That folder holds keys and cannot be used by a plugin.".into())
}
pub(super) fn refuse_sensitive(paths: &[&Path], ctx: &FileScopeContext) -> Res<()> {
    for p in paths {
        if let Some(r) = sensitive_reason(p, ctx) {
            return Err(err("sensitive-file", r));
        }
    }
    Ok(())
}
pub(super) fn overlaps_protected(real: &Path, roots: &[PathBuf]) -> bool {
    roots
        .iter()
        .any(|r| inside_loose(real, r) || inside_loose(r, real))
        || is_wsl_or_loopback(real)
}
pub(super) fn check_grantable_root(store: &PluginFileGrantsStore, real: &Path) -> Res<()> {
    let sys = real.parent().is_none() || sys_roots().iter().any(|r| inside_loose(real, r));
    ensure(
        !sys,
        "protected",
        "That is a system folder and cannot be shared with a plugin.",
    )?;
    let roots = effective_protected(store);
    let ov = overlaps_protected(real, &roots) || overlaps_by_id(real, &roots);
    ensure(
        !ov,
        "protected",
        "That folder holds Hermes data and cannot be shared with a plugin.",
    )?;
    ensure(
        !on_pseudo_fs(real),
        "protected",
        "That is a kernel filesystem and cannot be used by a plugin.",
    )?;
    let ctx = FileScopeContext {
        hermes_homes: roots,
        ..Default::default()
    };
    let sens = sensitive_reason(real, &ctx).is_some()
        || sensitive_reason(&real.join("entry"), &ctx).is_some();
    ensure(
        !sens,
        "protected",
        "That folder holds keys or credentials and cannot be shared with a plugin.",
    )
}
pub(super) fn verify_grant_root(root: &Path) -> Res<PathBuf> {
    let real = fs::canonicalize(root)
        .map_err(|_| err("folder-missing", "The granted folder no longer exists."))?;
    ensure(
        real == root,
        "folder-changed",
        "The granted folder was moved or replaced; grant it again.",
    )?;
    ensure(
        real.is_dir(),
        "not-a-directory",
        "The granted folder is not a directory.",
    )?;
    Ok(real)
}
pub(super) fn parse_rel(raw: &str) -> Res<Vec<String>> {
    ensure(
        raw.len() <= REL_PATH_MAX && !raw.contains('\0'),
        "invalid-path",
        "Path must be a relative path.",
    )?;
    ensure(
        !raw.starts_with(['/', '\\']) && !is_win_drive_or_unc(raw),
        "invalid-path",
        "Path must be relative.",
    )?;
    let mut parts = Vec::new();
    for p in raw
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
    {
        ensure(
            p != ".." && p.len() <= SEGMENT_MAX && !p.eq_ignore_ascii_case("..namedfork"),
            "invalid-path",
            "Path may not leave the folder.",
        )?;
        ensure(
            !(cfg!(windows) && (p.contains(':') || p.ends_with(['.', ' ']) || is_win_reserved(p))),
            "invalid-path",
            "Invalid Windows segment.",
        )?;
        parts.push(p.to_owned());
    }
    Ok(parts)
}
/// Strips a strict Windows verbatim drive prefix (`\\?\<A-Za-z>:\`) to `<A-Za-z>:\...`.
pub(super) fn strip_windows_verbatim_drive(path: &str) -> Option<&str> {
    let b = path.as_bytes();
    (b.len() >= 7
        && b.starts_with(br"\\?\")
        && b[4].is_ascii_alphabetic()
        && b[5] == b':'
        && b[6] == b'\\')
        .then(|| &path[4..])
}
pub(super) fn split_rel_or_abs(real_root: &Path, raw: &str) -> Res<Vec<String>> {
    ensure(
        cfg!(windows) || (!is_win_drive_or_unc(raw) && !raw.starts_with('\\')),
        "invalid-path",
        "Drive/UNC paths are not allowed.",
    )?;
    if !(raw.starts_with('/') || (cfg!(windows) && Path::new(raw).is_absolute())) {
        return parse_rel(raw);
    }
    let (raw, root) = if cfg!(windows) {
        let r = strip_windows_verbatim_drive(raw).unwrap_or(raw);
        let p = real_root
            .to_str()
            .and_then(strip_windows_verbatim_drive)
            .map_or(real_root, Path::new);
        (r, p)
    } else {
        (raw, real_root)
    };
    ensure(
        !raw.starts_with("\\\\") && !raw.starts_with("//"),
        "invalid-path",
        "UNC paths are not allowed.",
    )?;
    ensure(
        !raw.split(['/', '\\'])
            .any(|s| s == ".." || s.eq_ignore_ascii_case("..namedfork")),
        "invalid-path",
        "Path may not leave the folder.",
    )?;
    let rel = Path::new(raw)
        .strip_prefix(root)
        .map_err(|_| err("outside-folder", "That path leaves the folder."))?;
    let mut parts = Vec::new();
    for c in rel.components() {
        match c {
            Component::CurDir => {}
            Component::Normal(s) => {
                let t = s
                    .to_str()
                    .ok_or_else(|| err("invalid-path", "Invalid UTF-8."))?;
                parts.extend(parse_rel(t)?);
            }
            _ => return Err(err("invalid-path", "Path may not leave the folder.")),
        }
    }
    Ok(parts)
}
pub(super) fn walk_confined(real_root: &Path, parts: &[String]) -> Res<PathBuf> {
    let mut cur = real_root.to_path_buf();
    for (i, seg) in parts.iter().enumerate() {
        let next = cur.join(seg);
        match fs::symlink_metadata(&next) {
            Ok(_) => {
                let c = fs::canonicalize(&next)
                    .map_err(|_| err("outside-folder", "That link is dangling."))?;
                ensure(
                    c.starts_with(real_root),
                    "outside-folder",
                    "That path leaves the folder.",
                )?;
                cur = c;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                cur = next;
                parts[i + 1..].iter().for_each(|r| cur.push(r));
                return Ok(cur);
            }
            Err(e) => return Err(map_io(e)),
        }
    }
    Ok(cur)
}
