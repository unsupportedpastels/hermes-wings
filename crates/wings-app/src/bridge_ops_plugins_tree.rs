//! Content-equality tree comparison and staged copy for unified desktop halves.
//!
//! Mirrors `apps/desktop/electron/desktop-half-tree.ts` and `publishDesktopTree`.

use super::super::super::bridge_ops_logs::open_regular_readonly;
use super::super::{PACKAGE_MARKER, remove_entry_nofollow};
use super::{DesktopHalfMarker, write_marker};
use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::fs::{self, File};
use std::hash::BuildHasher;
use std::io::{self, ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

/// Maximum total size of a published desktop plugin tree (64 MiB).
pub const DESKTOP_TREE_MAX_BYTES: u64 = 64 * 1024 * 1024;
const COMPARE_CHUNK: usize = 64 * 1024;
const MAX_LINKED_COPY_DEPTH: usize = 32;
const ROOT_LAYOUT_SKIP: &[&str] = &[".git", "__pycache__"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TreeEntry {
    File(u64),
    Link,
}

struct StagingGuard(PathBuf);
impl Drop for StagingGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn should_skip(name: &str, root_layout: bool) -> bool {
    root_layout && ROOT_LAYOUT_SKIP.contains(&name)
}

fn tree_listing(folder: &Path, root_layout: bool) -> Option<BTreeMap<String, TreeEntry>> {
    let mut listing = BTreeMap::new();
    let mut pending = vec![(folder.to_path_buf(), String::new())];
    let mut total: u64 = 0;
    while let Some((dir, prefix)) = pending.pop() {
        for entry in fs::read_dir(&dir).ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            let rel = format!("{prefix}{name}");
            if should_skip(&name, root_layout) || rel == PACKAGE_MARKER {
                continue;
            }
            let ft = entry.file_type().ok()?;
            if ft.is_symlink() {
                listing.insert(rel, TreeEntry::Link);
            } else if ft.is_dir() {
                pending.push((entry.path(), format!("{rel}/")));
            } else if ft.is_file() {
                let size = fs::symlink_metadata(entry.path()).ok()?.len();
                total = total.checked_add(size)?;
                if total > DESKTOP_TREE_MAX_BYTES {
                    return None;
                }
                listing.insert(rel, TreeEntry::File(size));
            } else {
                return None;
            }
        }
    }
    Some(listing)
}

fn read_chunk(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

fn same_bytes(a: &Path, b: &Path) -> bool {
    let Ok((mut left, l_len)) = open_regular_readonly(a) else {
        return false;
    };
    let Ok((mut right, r_len)) = open_regular_readonly(b) else {
        return false;
    };
    if l_len != r_len || l_len > DESKTOP_TREE_MAX_BYTES {
        return false;
    }
    let mut lbuf = vec![0u8; COMPARE_CHUNK];
    let mut rbuf = vec![0u8; COMPARE_CHUNK];
    loop {
        let Ok(ln) = read_chunk(&mut left, &mut lbuf) else {
            return false;
        };
        let Ok(rn) = read_chunk(&mut right, &mut rbuf) else {
            return false;
        };
        if ln != rn || lbuf[..ln] != rbuf[..rn] {
            return false;
        }
        if ln == 0 {
            return true;
        }
    }
}

pub(super) fn same_bytes_following(a: &Path, b: &Path) -> bool {
    let Ok((ca, cb)) = fs::canonicalize(a).and_then(|x| fs::canonicalize(b).map(|y| (x, y))) else {
        return false;
    };
    same_bytes(&ca, &cb)
}

fn lexical_resolve(base: &Path, rel: &Path) -> PathBuf {
    let mut out = if rel.is_absolute() {
        PathBuf::new()
    } else {
        base.to_path_buf()
    };
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn same_link(source_dir: &Path, target: &Path, rel: &str) -> bool {
    let src = source_dir.join(rel);
    let dst = target.join(rel);
    let src_real = fs::canonicalize(&src).ok();
    let dst_real = fs::canonicalize(&dst).ok();
    if let (Some(sr), Some(dr)) = (&src_real, &dst_real)
        && sr == dr
    {
        return true;
    }
    let src_txt = fs::read_link(&src).ok();
    let dst_txt = fs::read_link(&dst).ok();
    if src_real.is_none() && dst_real.is_none() {
        let (Some(st), Some(dt)) = (src_txt, dst_txt) else {
            return false;
        };
        if st == dt {
            return true;
        }
        let Some(sd) = src.parent().and_then(|p| fs::canonicalize(p).ok()) else {
            return false;
        };
        let Some(dd) = dst.parent().and_then(|p| fs::canonicalize(p).ok()) else {
            return false;
        };
        return lexical_resolve(&sd, &st) == lexical_resolve(&dd, &dt);
    }
    if let (Some(st), Some(dt), Some(sr)) = (&src_txt, &dst_txt, &src_real)
        && !st.is_absolute()
        && st == dt
        && let Ok(half) = fs::canonicalize(source_dir)
        && sr.starts_with(half)
    {
        return true;
    }
    fs::metadata(&src).is_ok_and(|m| m.is_file())
        && fs::metadata(&dst).is_ok_and(|m| m.is_file())
        && same_bytes_following(&src, &dst)
}

/// Content-equality check matching `desktop-half-tree.ts` `copyHolds`.
pub(crate) fn copy_holds(source_dir: &Path, target: &Path, root_layout: bool, plain: bool) -> bool {
    let (Some(src), Some(dst)) = (
        tree_listing(source_dir, root_layout),
        tree_listing(target, root_layout),
    ) else {
        return false;
    };
    if src != dst {
        return false;
    }
    if plain && src.values().any(|e| matches!(e, TreeEntry::Link)) {
        return false;
    }
    src.iter().all(|(rel, kind)| match kind {
        TreeEntry::File(_) => same_bytes(&source_dir.join(rel), &target.join(rel)),
        TreeEntry::Link => same_link(source_dir, target, rel),
    })
}

fn assert_plain_desktop_tree(
    root: &Path,
    source_dir: &Path,
    root_layout: bool,
) -> Result<(), String> {
    let rel = source_dir
        .strip_prefix(root)
        .map_err(|_| "The desktop plugin folder escapes its package.".to_owned())?;
    let mut walked = root.to_path_buf();
    for comp in rel.components() {
        if let Component::Normal(part) = comp {
            walked.push(part);
            let meta = fs::symlink_metadata(&walked).map_err(|e| e.to_string())?;
            if meta.file_type().is_symlink() {
                return Err(
                    "The desktop plugin folder is a symbolic link; it is not installed.".to_owned(),
                );
            }
        }
    }
    let mut total: u64 = 0;
    let mut pending = vec![source_dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if should_skip(&name, root_layout) {
                continue;
            }
            let full = entry.path();
            let ft = entry.file_type().map_err(|e| e.to_string())?;
            if ft.is_symlink() {
                let shown = full.strip_prefix(source_dir).unwrap_or(&full);
                return Err(format!(
                    "The desktop plugin contains a symbolic link ({}); it is not installed.",
                    shown.display()
                ));
            }
            if ft.is_dir() {
                pending.push(full);
            } else if ft.is_file() {
                let size = fs::symlink_metadata(&full)
                    .map_err(|e| e.to_string())?
                    .len();
                total = total.saturating_add(size);
                if total > DESKTOP_TREE_MAX_BYTES {
                    return Err(format!(
                        "The desktop plugin is larger than {} MB.",
                        DESKTOP_TREE_MAX_BYTES / (1024 * 1024)
                    ));
                }
            } else {
                return Err(format!(
                    "The desktop plugin contains a non-regular entry ({name})."
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn unique_suffix() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let hash = RandomState::new().hash_one((std::process::id(), seq, SystemTime::now())) as u32;
    format!("{}-{seq}-{hash:08x}", std::process::id())
}

fn create_staging_root(parent: &Path, name: &str) -> Result<StagingGuard, String> {
    for _ in 0..8 {
        let candidate = parent.join(format!(".{name}.staging-{}", unique_suffix()));
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(StagingGuard(candidate)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("failed to create staging dir: {e}")),
        }
    }
    Err("could not allocate unique staging directory".to_owned())
}

fn copy_file_capped(src: &Path, dst: &Path, total: &mut u64) -> Result<(), String> {
    let (mut reader, len) = open_regular_readonly(src).map_err(|e| e.to_string())?;
    if total.saturating_add(len) > DESKTOP_TREE_MAX_BYTES {
        return Err(format!(
            "The desktop plugin is larger than {} MB.",
            DESKTOP_TREE_MAX_BYTES / (1024 * 1024)
        ));
    }
    let mut writer = File::create_new(dst).map_err(|e| e.to_string())?;
    let remaining = DESKTOP_TREE_MAX_BYTES.saturating_sub(*total);
    let copied = io::copy(&mut reader.by_ref().take(remaining + 1), &mut writer)
        .map_err(|e| e.to_string())?;
    *total = total.saturating_add(copied);
    if *total > DESKTOP_TREE_MAX_BYTES {
        return Err(format!(
            "The desktop plugin is larger than {} MB.",
            DESKTOP_TREE_MAX_BYTES / (1024 * 1024)
        ));
    }
    Ok(())
}

fn copy_tree_rec(
    src_dir: &Path,
    dst_dir: &Path,
    root_layout: bool,
    plain: bool,
    depth: usize,
    total: &mut u64,
) -> Result<(), String> {
    if depth > MAX_LINKED_COPY_DEPTH {
        return Err("The desktop plugin directory nesting is too deep.".to_owned());
    }
    fs::create_dir_all(dst_dir).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src_dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if should_skip(&name, root_layout) {
            continue;
        }
        let src = entry.path();
        let dst = dst_dir.join(entry.file_name());
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_symlink() {
            if plain {
                return Err(format!(
                    "The desktop plugin contains a symbolic link ({name}); it is not installed."
                ));
            }
            let link_target = fs::read_link(&src).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(&link_target, &dst).map_err(|e| e.to_string())?;
            #[cfg(not(unix))]
            {
                let _ = link_target;
                if fs::metadata(&src).is_ok_and(|m| m.is_file()) {
                    let real = fs::canonicalize(&src).map_err(|e| e.to_string())?;
                    copy_file_capped(&real, &dst, total)?;
                }
            }
        } else if ft.is_dir() {
            copy_tree_rec(&src, &dst, root_layout, plain, depth + 1, total)?;
        } else if ft.is_file() {
            copy_file_capped(&src, &dst, total)?;
        } else {
            return Err(format!(
                "The desktop plugin contains a non-regular entry ({name})."
            ));
        }
    }
    Ok(())
}

pub(super) fn publish_desktop_tree(
    source_dir: &Path,
    plain_within: Option<&Path>,
    target: &Path,
    root_layout: bool,
    marker: &DesktopHalfMarker,
) -> Result<(), String> {
    if let Some(root) = plain_within {
        assert_plain_desktop_tree(root, source_dir, root_layout)?;
    }
    let parent = target
        .parent()
        .ok_or_else(|| "target path has no parent".to_owned())?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "target path has invalid name".to_owned())?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let staging_guard = create_staging_root(parent, name)?;
    let staged = staging_guard.0.join(name);
    let real_src = fs::canonicalize(source_dir).map_err(|e| e.to_string())?;
    let mut total = 0u64;
    copy_tree_rec(
        &real_src,
        &staged,
        root_layout,
        plain_within.is_some(),
        0,
        &mut total,
    )?;
    write_marker(&staged, marker)?;
    if fs::symlink_metadata(target).is_ok() {
        remove_entry_nofollow(target)?;
    }
    fs::rename(&staged, target).map_err(|e| format!("failed to publish desktop half: {e}"))
}
