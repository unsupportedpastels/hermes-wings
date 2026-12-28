//! Confined filesystem operations for [`super`] (`ctx.files`), mirroring
//! `plugin-files-ops.ts`.
use super::guards::{
    dedup_paths, effective_protected, inside_loose, is_wsl_or_loopback, mounted_protected,
    on_pseudo_fs, overlaps_protected, parse_rel, refuse_sensitive, resolve_best, sys_roots,
    verify_grant_root, walk_confined,
};
use super::{
    DATA_URL_MAX_BYTES, LIST_MAX_ENTRIES, PLUGIN_DATA_FOLDER, PluginFileAccess,
    PluginFileGrantsStore, Res, TEXT_MAX_BYTES, TrashHandler, data_dir_name, ensure, err, io_err,
    list_grants, map_io, mtime_ms, valid_gid,
};
use crate::upstream::bridge_ops::themes::ensure_private_dir;
use serde_json::{Value, json};
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use wings_webview::policy::FileScopeContext;
#[cfg(unix)]
use wings_webview::policy::OPEN_NOFOLLOW_NONBLOCK;

const BINARY_SNIFF_BYTES: usize = 8000;
const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(super) struct Opened {
    pub(super) root: PathBuf,
    pub(super) access: PluginFileAccess,
    pub(super) avoid: Vec<PathBuf>,
}
struct Resolved {
    root: PathBuf,
    parts: Vec<String>,
    parent: Option<PathBuf>,
    entry: PathBuf,
    target: PathBuf,
    stat: Option<Metadata>,
}

pub(super) fn open_folder(store: &PluginFileGrantsStore, pid: &str, folder: &str) -> Res<Opened> {
    let hermes = dedup_paths(
        store
            .protected_roots
            .iter()
            .map(|p| resolve_best(p))
            .chain(sys_roots()),
    );
    if folder == PLUGIN_DATA_FOLDER {
        let dir = store
            .config_dir
            .join("plugin-files")
            .join("data")
            .join(data_dir_name(pid));
        ensure_private_dir(&dir).map_err(io_err)?;
        return Ok(Opened {
            root: fs::canonicalize(&dir).map_err(map_io)?,
            access: PluginFileAccess::ReadWrite,
            avoid: hermes,
        });
    }
    let grant = valid_gid(folder)
        .then(|| list_grants(store, pid))
        .transpose()?
        .and_then(|rows| rows.into_iter().find(|r| r.id == folder))
        .ok_or_else(|| err("not-granted", "This plugin has no access to that folder."))?;
    let root = verify_grant_root(&grant.root)?;
    let avoid = effective_protected(store);
    ensure(
        !overlaps_protected(&root, &avoid) && !on_pseudo_fs(&root),
        "protected",
        "Folder overlaps Hermes data.",
    )?;
    Ok(Opened {
        root,
        access: grant.access,
        avoid,
    })
}
fn guard_inside(f: &Opened, real: &Path) -> Res<()> {
    ensure(
        real.starts_with(&f.root),
        "outside-folder",
        "That path leaves the folder.",
    )?;
    let prot = f.avoid.iter().any(|r| inside_loose(real, r)) || is_wsl_or_loopback(real);
    ensure(
        !prot && !mounted_protected(real, &f.root, &f.avoid),
        "protected",
        "That path is Hermes data.",
    )
}
fn resolve_entry(f: &Opened, rel: &str) -> Res<Resolved> {
    let parts = parse_rel(rel)?;
    if parts.is_empty() {
        let stat = Some(fs::metadata(&f.root).map_err(map_io)?);
        return Ok(Resolved {
            root: f.root.clone(),
            parts,
            parent: None,
            entry: f.root.clone(),
            target: f.root.clone(),
            stat,
        });
    }
    let mut prel = f.root.clone();
    parts[..parts.len() - 1].iter().for_each(|s| prel.push(s));
    let parent = fs::canonicalize(&prel)
        .map_err(|_| err("not-found", "The parent folder does not exist."))?;
    guard_inside(f, &parent)?;
    let entry = parent.join(&parts[parts.len() - 1]);
    if let Err(e) = fs::symlink_metadata(&entry) {
        return if e.kind() == ErrorKind::NotFound {
            Ok(Resolved {
                root: f.root.clone(),
                parts,
                parent: Some(parent),
                entry: entry.clone(),
                target: entry,
                stat: None,
            })
        } else {
            Err(map_io(e))
        };
    }
    let target =
        fs::canonicalize(&entry).map_err(|_| err("outside-folder", "That link is dangling."))?;
    guard_inside(f, &target)?;
    ensure(
        !on_pseudo_fs(&target),
        "protected",
        "That is a kernel filesystem.",
    )?;
    let stat = fs::symlink_metadata(&target).map_err(map_io)?;
    ensure(
        !stat.file_type().is_symlink(),
        "outside-folder",
        "The file changed while being checked.",
    )?;
    Ok(Resolved {
        root: f.root.clone(),
        parts,
        parent: Some(parent),
        entry,
        target,
        stat: Some(stat),
    })
}
fn same_file(a: &Metadata, b: &Metadata) -> bool {
    #[cfg(unix)]
    {
        a.dev() == b.dev() && a.ino() == b.ino()
    }
    #[cfg(not(unix))]
    {
        a.file_type() == b.file_type() && a.len() == b.len()
    }
}
fn check_plain(stat: &Metadata) -> Res<()> {
    ensure(
        stat.file_type().is_file(),
        "not-a-file",
        "That path is not a regular file.",
    )?;
    #[cfg(unix)]
    ensure(
        stat.nlink() <= 1,
        "protected",
        "That file is hard-linked elsewhere.",
    )?;
    Ok(())
}
fn check_unchanged(r: &Resolved, opened: Option<&Metadata>) -> Res<()> {
    let exp = r
        .stat
        .as_ref()
        .ok_or_else(|| err("outside-folder", "The file changed while being used."))?;
    let p_ok = opened.is_some()
        || r.parent
            .as_ref()
            .is_none_or(|p| fs::canonicalize(p).ok().as_deref() == Some(p.as_path()));
    let real = fs::canonicalize(if opened.is_some() {
        &r.target
    } else {
        &r.entry
    })
    .ok();
    let now = real.as_deref().and_then(|p| fs::symlink_metadata(p).ok());
    let cur = opened.unwrap_or(exp);
    ensure(
        p_ok && real.as_deref() == Some(r.target.as_path())
            && same_file(cur, exp)
            && now.is_some_and(|n| same_file(&n, cur)),
        "outside-folder",
        "The file changed while being used.",
    )
}
fn open_nofollow(path: &Path, write: bool) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.read(true).write(write);
    #[cfg(unix)]
    o.custom_flags(OPEN_NOFOLLOW_NONBLOCK);
    o.open(path)
}
fn resolve_existing_child(
    f: &Opened,
    ctx: &FileScopeContext,
    rel: &str,
) -> Res<(Resolved, PathBuf)> {
    let r = resolve_entry(f, rel)?;
    let p = r.parent.clone().ok_or_else(|| {
        err(
            "invalid-path",
            "Path must be inside the folder, not the root.",
        )
    })?;
    ensure(r.stat.is_some(), "not-found", "No such file or folder.")?;
    refuse_sensitive(&[&r.entry, &r.target], ctx)?;
    Ok((r, p))
}
pub(super) fn op_list(f: &Opened, rel: &str) -> Res<Value> {
    let r = resolve_entry(f, rel)?;
    let st = r
        .stat
        .as_ref()
        .ok_or_else(|| err("not-found", "That path is not a folder."))?;
    ensure(st.is_dir(), "not-a-directory", "That path is not a folder.")?;
    check_unchanged(&r, None)?;
    let dirents = fs::read_dir(&r.target)
        .map_err(map_io)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_io)?;
    check_unchanged(&r, None)?;
    let truncated = dirents.len() > LIST_MAX_ENTRIES;
    let mut entries = Vec::with_capacity(dirents.len().min(LIST_MAX_ENTRIES));
    for d in dirents.into_iter().take(LIST_MAX_ENTRIES) {
        let name = d.file_name().to_string_lossy().into_owned();
        let ft = d.file_type().map_err(map_io)?;
        let is_dir = if ft.is_symlink() {
            let Some(real) = fs::canonicalize(r.target.join(&name))
                .ok()
                .filter(|p| p.starts_with(&r.root))
            else {
                continue;
            };
            fs::metadata(&real).map_err(map_io)?.is_dir()
        } else {
            ft.is_dir()
        };
        let rp = if r.parts.is_empty() {
            name.clone()
        } else {
            format!("{}/{name}", r.parts.join("/"))
        };
        entries.push(json!({ "name": name, "path": rp, "isDirectory": is_dir }));
    }
    Ok(json!({ "ok": true, "entries": entries, "truncated": truncated }))
}
pub(super) fn op_stat(f: &Opened, rel: &str) -> Res<Value> {
    Ok(match resolve_entry(f, rel)?.stat {
        Some(m) => json!({
            "ok": true,
            "exists": true,
            "isDirectory": m.is_dir(),
            "size": m.len(),
            "mtimeMs": mtime_ms(&m),
        }),
        None => json!({ "ok": true, "exists": false }),
    })
}
pub(super) fn op_read(
    f: &Opened,
    ctx: &FileScopeContext,
    rel: &str,
    as_data_url: bool,
) -> Res<Value> {
    let max = if as_data_url {
        DATA_URL_MAX_BYTES
    } else {
        TEXT_MAX_BYTES
    };
    let r = resolve_entry(f, rel)?;
    let stat = r
        .stat
        .as_ref()
        .ok_or_else(|| err("not-found", "No such file."))?;
    ensure(!stat.is_dir(), "is-directory", "That path is a folder.")?;
    check_plain(stat)?;
    let big = || {
        err(
            "too-large",
            format!("File is larger than {} MiB.", max / (1024 * 1024)),
        )
    };
    if stat.len() > max as u64 {
        return Err(big());
    }
    refuse_sensitive(&[&r.entry, &r.target], ctx)?;
    let file = open_nofollow(&r.target, false).map_err(map_io)?;
    let opened = file.metadata().map_err(map_io)?;
    check_unchanged(&r, Some(&opened))?;
    check_plain(&opened)?;
    let mut data = Vec::with_capacity((opened.len() as usize).min(max).min(64 * 1024));
    file.take(max as u64 + 1)
        .read_to_end(&mut data)
        .map_err(map_io)?;
    if data.len() > max {
        return Err(big());
    }
    if as_data_url {
        let url = format!("data:{};base64,{}", mime_for(&r.target), b64(&data));
        return Ok(json!({ "ok": true, "url": url }));
    }
    ensure(
        !data[..data.len().min(BINARY_SNIFF_BYTES)].contains(&0),
        "binary",
        "File is binary; use readDataUrl.",
    )?;
    Ok(json!({
        "ok": true,
        "text": String::from_utf8_lossy(&data),
        "size": data.len(),
        "mtimeMs": mtime_ms(stat),
    }))
}
pub(super) fn op_write(
    f: &Opened,
    ctx: &FileScopeContext,
    rel: &str,
    text: &str,
    exclusive: bool,
) -> Res<Value> {
    ensure(
        text.len() <= TEXT_MAX_BYTES,
        "too-large",
        "Text is larger than 4 MiB.",
    )?;
    let r = resolve_entry(f, rel)?;
    ensure(
        r.parent.is_some(),
        "invalid-path",
        "Path must be inside the folder, not the root.",
    )?;
    ensure(
        !r.stat.as_ref().is_some_and(Metadata::is_dir),
        "is-directory",
        "That path is a folder.",
    )?;
    ensure(
        !(r.stat.is_some() && exclusive),
        "exists",
        "A file with that name already exists.",
    )?;
    refuse_sensitive(&[&r.entry, &r.target], ctx)?;
    if let Some(stat) = &r.stat {
        check_plain(stat)?;
        let mut file = open_nofollow(&r.target, true).map_err(map_io)?;
        let opened = file.metadata().map_err(map_io)?;
        check_unchanged(&r, Some(&opened))?;
        check_plain(&opened)?;
        file.set_len(0)
            .and_then(|()| file.write_all(text.as_bytes()))
            .and_then(|()| file.sync_all())
            .map_err(map_io)?;
    } else {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&r.entry)
            .map_err(map_io)?;
        let created = file.metadata().map_err(map_io)?;
        let real = fs::canonicalize(&r.entry).ok();
        let landed = real.as_deref().and_then(|p| fs::symlink_metadata(p).ok());
        if real.as_deref() != Some(r.entry.as_path())
            || landed.as_ref().is_none_or(|l| !same_file(l, &created))
        {
            if let (Some(rp), Some(l)) = (real, landed)
                && same_file(&l, &created)
            {
                let _ = fs::remove_file(rp);
            }
            return Err(err(
                "outside-folder",
                "The folder changed while the file was being created.",
            ));
        }
        file.write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(map_io)?;
    }
    let stat = fs::metadata(&r.target).map_err(map_io)?;
    Ok(json!({
        "ok": true,
        "path": r.parts.join("/"),
        "size": stat.len(),
        "mtimeMs": mtime_ms(&stat),
    }))
}
pub(super) fn op_rename(f: &Opened, ctx: &FileScopeContext, rel: &str, raw: &str) -> Res<Value> {
    let name = raw.trim();
    let ok =
        parse_rel(name).is_ok_and(|v| v.len() == 1) && !name.contains(['/', '\\']) && name != ".";
    ensure(ok, "invalid-path", "A new name is one plain name.")?;
    let (r, parent) = resolve_existing_child(f, ctx, rel)?;
    let dest = parent.join(name);
    refuse_sensitive(&[&dest], ctx)?;
    if fs::symlink_metadata(&dest).is_ok() {
        return Err(err("exists", format!("\"{name}\" already exists.")));
    }
    check_unchanged(&r, None)?;
    fs::rename(&r.entry, &dest).map_err(map_io)?;
    let in_p = dest
        .parent()
        .and_then(|p| fs::canonicalize(p).ok())
        .as_deref()
        == Some(parent.as_path());
    let exp = r
        .stat
        .as_ref()
        .ok_or_else(|| err("outside-folder", "Missing stat."))?;
    if !in_p || fs::metadata(&dest).ok().is_none_or(|l| !same_file(&l, exp)) {
        if fs::symlink_metadata(&r.entry).is_err() {
            let _ = fs::rename(&dest, &r.entry);
        }
        return Err(err(
            "outside-folder",
            "The folder changed during the rename.",
        ));
    }
    let mut parts = r.parts[..r.parts.len() - 1].to_vec();
    parts.push(name.to_owned());
    Ok(json!({ "ok": true, "path": parts.join("/") }))
}
pub(super) fn op_remove(
    f: &Opened,
    ctx: &FileScopeContext,
    rel: &str,
    trash: Option<&TrashHandler>,
    del_rec: Option<bool>,
) -> Res<Value> {
    let (r, _) = resolve_existing_child(f, ctx, rel)?;
    check_unchanged(&r, None)?;
    if let Some(recursive) = del_rec {
        let m = fs::symlink_metadata(&r.entry).map_err(map_io)?;
        let res = if !m.file_type().is_dir() {
            fs::remove_file(&r.entry)
        } else if recursive {
            fs::remove_dir_all(&r.entry)
        } else {
            fs::remove_dir(&r.entry)
        };
        res.map_err(map_io)?;
    } else {
        let h = trash.ok_or_else(|| {
            err(
                "io-error",
                "OS trash handler is not configured on this host.",
            )
        })?;
        h(&r.entry).map_err(map_io)?;
    }
    Ok(json!({ "ok": true }))
}
pub(super) fn op_mkdir(
    f: &Opened,
    ctx: &FileScopeContext,
    rel: &str,
    recursive: bool,
) -> Res<Value> {
    let parts = parse_rel(rel)?;
    ensure(
        !parts.is_empty(),
        "invalid-path",
        "Cannot create the granted folder itself.",
    )?;
    let mut prefix = f.root.clone();
    for seg in &parts {
        prefix.push(seg);
        refuse_sensitive(&[&prefix], ctx)?;
    }
    let target = walk_confined(&f.root, &parts)?;
    guard_inside(f, &target)?;
    refuse_sensitive(&[&target], ctx)?;
    if !recursive {
        let r = resolve_entry(f, rel)?;
        ensure(
            r.parent.is_some() && r.stat.is_none(),
            "exists",
            "A file or folder already exists.",
        )?;
        refuse_sensitive(&[&r.entry, &r.target], ctx)?;
        fs::create_dir(&r.entry).map_err(map_io)?;
    } else {
        DirBuilder::new()
            .recursive(true)
            .create(&target)
            .map_err(map_io)?;
    }
    Ok(json!({ "ok": true, "path": parts.join("/") }))
}
fn mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("avif") => "image/avif",
        Some("bmp") => "image/bmp",
        Some("gif") => "image/gif",
        Some("ico") => "image/x-icon",
        Some("jpeg" | "jpg") => "image/jpeg",
        Some("png") => "image/png",
        Some("svg") => "image/svg+xml",
        Some("webp") => "image/webp",
        _ => "application/octet-stream",
    }
}
fn b64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, rem) = input.as_chunks::<3>();
    for c in chunks {
        let n = (u32::from(c[0]) << 16) | (u32::from(c[1]) << 8) | u32::from(c[2]);
        for s in [18, 12, 6, 0] {
            out.push(char::from(B64[((n >> s) & 0x3f) as usize]));
        }
    }
    if let [a] = rem {
        let n = u32::from(*a) << 16;
        out.extend([
            char::from(B64[(n >> 18) as usize]),
            char::from(B64[((n >> 12) & 0x3f) as usize]),
            '=',
            '=',
        ]);
    } else if let [a, b] = rem {
        let n = (u32::from(*a) << 16) | (u32::from(*b) << 8);
        for s in [18, 12, 6] {
            out.push(char::from(B64[((n >> s) & 0x3f) as usize]));
        }
        out.push('=');
    }
    out
}
