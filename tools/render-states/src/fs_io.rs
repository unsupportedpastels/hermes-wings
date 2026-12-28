//! Bounded, symlink-safe filesystem helpers for `wings-render-states`.

use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{Context, Result, bail};

pub(crate) const EXPECTED_FAMILIES: [&str; 11] = [
    "Wings Sans",
    "Oswald",
    "Noto Sans Thai",
    "JetBrains Mono",
    "KaTeX_AMS",
    "KaTeX_Main",
    "KaTeX_Math",
    "KaTeX_Size1",
    "KaTeX_Size2",
    "KaTeX_Size3",
    "KaTeX_Size4",
];

/// `O_NOFOLLOW | O_NONBLOCK` for `OpenOptionsExt::custom_flags` without pulling in `libc`.
#[cfg(unix)]
fn open_nofollow_nonblock() -> i32 {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", _) => 0x0100 | 0x0004,
        ("linux", "aarch64" | "arm" | "powerpc" | "powerpc64") => 0o100000 | 0o4000,
        ("linux", "x86_64" | "x86" | "riscv64" | "loongarch64" | "s390x") => 0o400000 | 0o4000,
        _ => 0,
    }
}

pub(crate) fn open_regular_nofollow(path: &Path) -> io::Result<(fs::File, fs::Metadata)> {
    let before = fs::symlink_metadata(path)?;
    if !before.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a regular file",
        ));
    }
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(open_nofollow_nonblock());
    }
    let file = opts.open(path)?;
    let opened = file.metadata()?;
    if !opened.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.dev() != before.dev() || opened.ino() != before.ino() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path changed while opening",
            ));
        }
    }
    Ok((file, opened))
}

pub(crate) fn read_json_file_bounded(path: &Path, max_bytes: u64) -> Result<String> {
    let (file, meta) =
        open_regular_nofollow(path).with_context(|| format!("open {}", path.display()))?;
    if meta.len() > max_bytes {
        bail!(
            "{} exceeds maximum JSON size of {max_bytes} bytes ({} bytes)",
            path.display(),
            meta.len()
        );
    }
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .with_context(|| format!("read {}", path.display()))?;
    if buf.len() as u64 > max_bytes {
        bail!(
            "{} exceeds maximum JSON size of {max_bytes} bytes",
            path.display()
        );
    }
    String::from_utf8(buf).with_context(|| format!("decode UTF-8 {}", path.display()))
}

pub(crate) fn write_file_atomic_nofollow(path: &Path, bytes: &[u8]) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            bail!("refusing to write through symlink: {}", path.display());
        }
        Ok(meta) if !meta.file_type().is_file() => {
            bail!("refusing to overwrite non-regular file: {}", path.display());
        }
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err).with_context(|| format!("stat {}", path.display())),
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("output");
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let (mut file, tmp_path) = loop {
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(open_nofollow_nonblock());
        }
        match opts.open(&candidate) {
            Ok(f) => break (f, candidate),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err).with_context(|| format!("create temp {}", candidate.display()));
            }
        }
    };
    let result = (|| -> Result<()> {
        file.write_all(bytes)
            .with_context(|| format!("write temp {}", tmp_path.display()))?;
        drop(file);
        if let Ok(meta) = fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            bail!("refusing to write through symlink: {}", path.display());
        }
        fs::rename(&tmp_path, path).with_context(|| format!("rename temp to {}", path.display()))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}
