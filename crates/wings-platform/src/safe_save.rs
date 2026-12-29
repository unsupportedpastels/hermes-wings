//! Replacing a file's text without losing anyone's work.
//!
//! The new text is staged beside the file and the two change places in one step, so the file is
//! never missing, empty, or half written. What was swapped out is then compared with what the user
//! last saw: when somebody else wrote the file in the meantime, their version goes back.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

/// What a save did.
#[derive(Debug, PartialEq, Eq)]
pub enum Saved {
    Written,
    /// The file no longer holds the expected text and was left as it is.
    Changed,
}

/// Replaces the text of the file at `path` with `new` if it still holds `expected`. Follows links
/// and keeps the file's permissions and owner.
pub fn replace_text(path: &Path, expected: &[u8], new: &[u8]) -> io::Result<Saved> {
    replace_with(path, expected, new, || {})
}

fn holds(path: &Path, expected: &[u8]) -> io::Result<bool> {
    let mut found = Vec::new();
    // One byte more than expected is enough to tell a longer file.
    File::open(path)?
        .take(expected.len() as u64 + 1)
        .read_to_end(&mut found)?;
    Ok(found == expected)
}

/// The staged copy; removed again unless the swap turned it into the old file.
struct Staged(PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn stage(target: &Path, new: &[u8]) -> io::Result<Staged> {
    let dir = target.parent().ok_or(ErrorKind::InvalidInput)?;
    let name = format!(".hermes-save-{}.tmp", uuid::Uuid::new_v4().simple());
    let staged = Staged(dir.join(name));
    // A copy brings the permissions along, and on macOS the access list and attributes.
    fs::copy(target, &staged.0)?;
    keep_owner(target, &staged.0)?;
    let mut file = OpenOptions::new().write(true).open(&staged.0)?;
    file.set_len(0)?;
    file.write_all(new)?;
    file.sync_all()?;
    Ok(staged)
}

#[cfg(unix)]
fn keep_owner(target: &Path, staged: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, chown};
    let (want, have) = (fs::metadata(target)?, fs::metadata(staged)?);
    if (want.uid(), want.gid()) != (have.uid(), have.gid()) {
        chown(staged, Some(want.uid()), Some(want.gid()))?;
        // Changing the owner may drop permission bits.
        fs::set_permissions(staged, want.permissions())?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn keep_owner(_: &Path, _: &Path) -> io::Result<()> {
    Ok(())
}

/// `gap` runs between the last look at the file and the swap; tests write to the file there.
fn replace_with(path: &Path, expected: &[u8], new: &[u8], gap: impl FnOnce()) -> io::Result<Saved> {
    let target = fs::canonicalize(path)?;
    if !fs::metadata(&target)?.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    // A swap needs no permission on the file itself, so ask for it here.
    drop(OpenOptions::new().write(true).open(&target)?);
    if !holds(&target, expected)? {
        return Ok(Saved::Changed);
    }
    let staged = stage(&target, new)?;
    if !holds(&target, expected)? {
        return Ok(Saved::Changed);
    }
    gap();
    swap(&staged.0, &target)?;
    if holds(&staged.0, expected)? {
        if let Some(dir) = target.parent().and_then(|d| File::open(d).ok()) {
            let _ = dir.sync_all();
        }
        return Ok(Saved::Written);
    }
    // Somebody wrote the file after the last look. Their text goes back in place.
    swap(&staged.0, &target)?;
    if !holds(&staged.0, new)? {
        // They wrote once more, onto ours; the newest text stays.
        swap(&staged.0, &target)?;
    }
    Ok(Saved::Changed)
}

/// Exchanges two paths on the same volume in one step, including app directories.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn swap(a: &Path, b: &Path) -> io::Result<()> {
    use std::ffi::{CString, c_char, c_int, c_uint};
    use std::os::unix::ffi::OsStrExt;

    #[cfg(target_os = "linux")]
    // SAFETY: the signature is that of glibc 2.28 and later.
    unsafe extern "C" {
        fn renameat2(
            from_dir: c_int,
            from: *const c_char,
            to_dir: c_int,
            to: *const c_char,
            flags: c_uint,
        ) -> c_int;
    }
    #[cfg(target_os = "macos")]
    // SAFETY: the signature is that of `<stdio.h>` since macOS 10.12.
    unsafe extern "C" {
        fn renamex_np(from: *const c_char, to: *const c_char, flags: c_uint) -> c_int;
    }

    let (a, b) = (
        CString::new(a.as_os_str().as_bytes())?,
        CString::new(b.as_os_str().as_bytes())?,
    );
    const EXCHANGE: c_uint = 2;
    #[cfg(target_os = "linux")]
    // SAFETY: both paths are NUL-terminated strings that outlive the call, and -100 is
    // `AT_FDCWD`, which absolute paths ignore.
    let done = unsafe { renameat2(-100, a.as_ptr(), -100, b.as_ptr(), EXCHANGE) };
    #[cfg(target_os = "macos")]
    // SAFETY: both paths are NUL-terminated strings that outlive the call.
    let done = unsafe { renamex_np(a.as_ptr(), b.as_ptr(), EXCHANGE) };
    if done == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Puts `a` in the place of `b` and leaves the old `b` at `a`.
#[cfg(windows)]
fn swap(a: &Path, b: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{REPLACE_FILE_FLAGS, ReplaceFileW};
    use windows::core::PCWSTR;

    let old = a.with_extension("old");
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
    let (from, to, kept) = (wide(a), wide(b), wide(&old));
    // SAFETY: the three paths are NUL-terminated and outlive the call; the reserved pointers are
    // null as documented.
    unsafe {
        ReplaceFileW(
            PCWSTR(to.as_ptr()),
            PCWSTR(from.as_ptr()),
            PCWSTR(kept.as_ptr()),
            REPLACE_FILE_FLAGS(0),
            None,
            None,
        )
    }?;
    fs::rename(&old, a)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn swap(_: &Path, _: &Path) -> io::Result<()> {
    Err(ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            let name = format!("wings-save-{}", uuid::Uuid::new_v4().simple());
            let dir = std::env::temp_dir().join(name);
            fs::create_dir(&dir).expect("dir");
            Self(dir)
        }
        fn files(&self) -> usize {
            fs::read_dir(&self.0).expect("list").count()
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_save_replaces_the_text_and_leaves_nothing_behind() {
        let dir = Dir::new();
        let file = dir.0.join("a.txt");
        fs::write(&file, "old\r\n").expect("write");
        assert_eq!(
            replace_text(&file, b"old\r\n", b"new\r\n").expect("save"),
            Saved::Written
        );
        assert_eq!(fs::read(&file).expect("read"), b"new\r\n");
        assert_eq!(dir.files(), 1);
    }

    #[test]
    fn a_changed_file_is_left_alone() {
        let dir = Dir::new();
        let file = dir.0.join("a.txt");
        fs::write(&file, "theirs").expect("write");
        assert_eq!(
            replace_text(&file, b"their", b"mine").expect("save"),
            Saved::Changed
        );
        assert_eq!(fs::read(&file).expect("read"), b"theirs");
        assert_eq!(dir.files(), 1);
    }

    #[test]
    fn a_write_in_the_last_moment_is_put_back() {
        let dir = Dir::new();
        let (file, other) = (dir.0.join("a.txt"), dir.0.join("b.txt"));
        // Once written over in place, once replaced by another file.
        for replaced in [false, true] {
            fs::write(&file, "seen").expect("write");
            let saved = replace_with(&file, b"seen", b"mine", || {
                if replaced {
                    fs::write(&other, "theirs").expect("write");
                    fs::rename(&other, &file).expect("rename");
                } else {
                    fs::write(&file, "theirs").expect("write");
                }
            });
            assert_eq!(saved.expect("save"), Saved::Changed);
            assert_eq!(fs::read(&file).expect("read"), b"theirs");
            assert_eq!(dir.files(), 1);
        }
    }

    #[cfg(unix)]
    #[test]
    fn permissions_and_links_are_kept_and_read_only_files_refused() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = Dir::new();
        let (file, link) = (dir.0.join("run.sh"), dir.0.join("link"));
        fs::write(&file, "a").expect("write");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o750)).expect("mode");
        symlink(&file, &link).expect("link");
        assert_eq!(
            replace_text(&link, b"a", b"b").expect("save"),
            Saved::Written
        );
        assert!(link.symlink_metadata().expect("link").is_symlink());
        assert_eq!(fs::read(&file).expect("read"), b"b");
        let mode = |p: &Path| fs::metadata(p).expect("mode").permissions().mode() & 0o777;
        assert_eq!(mode(&file), 0o750);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o440)).expect("mode");
        // Root may write anything.
        if OpenOptions::new().write(true).open(&file).is_err() {
            assert!(replace_text(&file, b"b", b"c").is_err());
            assert_eq!(fs::read(&file).expect("read"), b"b");
        }
        assert_eq!(dir.files(), 2);
    }
}
