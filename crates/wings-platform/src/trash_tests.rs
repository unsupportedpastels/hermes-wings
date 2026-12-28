use super::*;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
    #[cfg(unix)]
    restore_writable: Vec<PathBuf>,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("wings-trash-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self {
            path,
            #[cfg(unix)]
            restore_writable: Vec::new(),
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in &self.restore_writable {
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
            }
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(unix)]
fn is_valid_deletion_date(raw: &str) -> bool {
    let b = raw.as_bytes();
    if b.len() != 19 {
        return false;
    }
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    if !(digits(0..4)
        && b[4] == b'-'
        && digits(5..7)
        && b[7] == b'-'
        && b[10] == b'T'
        && digits(8..10)
        && digits(11..13)
        && b[13] == b':'
        && digits(14..16)
        && b[16] == b':'
        && digits(17..19))
    {
        return false;
    }
    let num = |s: &str| s.parse::<u32>().ok();
    matches!(
        (
            num(&raw[5..7]),
            num(&raw[8..10]),
            num(&raw[11..13]),
            num(&raw[14..16]),
            num(&raw[17..19]),
        ),
        (
            Some(1..=12),
            Some(1..=31),
            Some(0..=23),
            Some(0..=59),
            Some(0..=59)
        )
    )
}

#[test]
fn trash_rejects_empty_relative_nul_root_and_missing_paths() {
    let tmp = TempDir::new("validate");
    assert!(real_trash_denied());

    for bad in [
        "",
        "relative.txt",
        "./relative.txt",
        "../escape.txt",
        "sub/file.txt",
        "/",
        "//",
        "///",
        "/.",
        "/..",
        "/tmp/../etc",
        "/tmp/./file",
        "/tmp/file\0bad",
        "\0",
        r"C:\",
        "C:/",
        "C:",
        r"\\?\C:\",
        r"d:\\",
    ] {
        assert!(
            matches!(
                move_to_trash(Path::new(bad)),
                Err(TrashError::InvalidPath(_))
            ),
            "expected InvalidPath for {bad:?}"
        );
    }

    let missing = tmp.path.join("does-not-exist.txt");
    assert!(matches!(move_to_trash(&missing), Err(TrashError::NotFound)));

    // Existing valid path stops at the test isolation guard without touching real Trash.
    let existing = tmp.path.join("safe.txt");
    fs::write(&existing, "keep").unwrap();
    assert!(matches!(
        move_to_trash(&existing),
        Err(TrashError::DisabledInTest)
    ));
    assert_eq!(fs::read_to_string(&existing).unwrap(), "keep");

    // `io::Error::from` preserves structured kinds and `Error::source`.
    assert_eq!(
        io::Error::from(TrashError::InvalidPath("bad")).kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        io::Error::from(TrashError::NotFound).kind(),
        ErrorKind::NotFound
    );
    assert_eq!(
        io::Error::from(TrashError::DisabledInTest).kind(),
        ErrorKind::PermissionDenied
    );
    assert_eq!(
        io::Error::from(TrashError::CrossDevice).kind(),
        ErrorKind::CrossesDevices
    );
    assert_eq!(
        io::Error::from(TrashError::Unavailable("nope".into())).kind(),
        ErrorKind::Unsupported
    );
    assert!(!TrashError::CrossDevice.to_string().is_empty());
    assert!(std::error::Error::source(&TrashError::Io(io::Error::other("disk"))).is_some());
    assert!(std::error::Error::source(&TrashError::DisabledInTest).is_none());
}

#[test]
fn trash_percent_encoding_follows_rfc3986_with_literal_slashes() {
    assert_eq!(
        percent_encode_trash_path(b"/tmp/AZaz09-._~/plain.txt"),
        "/tmp/AZaz09-._~/plain.txt"
    );
    assert_eq!(
        percent_encode_trash_path(b"/tmp/my file #1?a=1&b=100%\ncaf\xC3\xA9.md"),
        "/tmp/my%20file%20%231%3Fa%3D1%26b%3D100%25%0Acaf%C3%A9.md"
    );
    assert_eq!(percent_encode_trash_path(b"/tmp/\xff\x80"), "/tmp/%FF%80");
}

#[test]
fn trash_windows_path_validation_and_drive_root() {
    let enc = |s: &str| {
        let units: Vec<u16> = s.encode_utf16().collect();
        encode_windows_trash_path(&units)
    };
    let decode = |buf: Vec<u16>| {
        assert_eq!(buf.last().copied(), Some(0));
        assert!(!buf[..buf.len() - 1].contains(&0));
        String::from_utf16(&buf[..buf.len() - 1]).unwrap()
    };
    let root = |s: &str| {
        let units: Vec<u16> = s.encode_utf16().collect();
        drive_root_for_path(&units).map(|r| {
            assert_eq!(r[3], 0);
            String::from_utf16(&r[..3]).unwrap()
        })
    };

    assert_eq!(
        decode(enc(r"C:\Work\note.txt").unwrap()),
        r"C:\Work\note.txt"
    );
    assert_eq!(
        decode(enc("D:/Work//sub/note.txt/").unwrap()),
        r"D:\Work\sub\note.txt"
    );
    assert_eq!(
        decode(enc(r"\\?\C:\Work\café.txt").unwrap()),
        r"C:\Work\café.txt"
    );
    assert_eq!(decode(enc(r"\\?\c:\Work\dir\").unwrap()), r"c:\Work\dir");

    assert_eq!(root(r"C:\Work\note.txt").as_deref(), Some(r"C:\"));
    assert_eq!(root("d:/work/file.txt").as_deref(), Some(r"D:\"));
    assert_eq!(root(r"\\?\c:\Work\dir\").as_deref(), Some(r"C:\"));
    assert_eq!(root(r"C:\").as_deref(), Some(r"C:\"));
    for no_root in [
        "",
        "C:",
        "C:relative.txt",
        r"\\?\C:/Work/a.txt",
        r"\\?\UNC\server\share\a.txt",
        r"\\.\C:\a.txt",
        r"\\server\share\a.txt",
        "/unix/path.txt",
        "C:\\Work\\a\0b.txt",
        "é:\\a.txt",
    ] {
        assert_eq!(root(no_root), None, "expected None root for {no_root:?}");
    }

    for bad in [
        "",
        r"C:\",
        "C:/",
        r"C:\\\",
        r"\\?\C:\",
        r"\\?\C:",
        r"\\?\C:/Work/a.txt",
        r"\\?\UNC\server\share\a.txt",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1\a.txt",
        r"\\?\Volume{00000000-0000-0000-0000-000000000000}\a.txt",
        r"\\.\C:\a.txt",
        r"\\server\share\a.txt",
        "//server/share/a.txt",
        r"\/server\share\a.txt",
        r"C:\Work\..\secret.txt",
        r"C:\Work\.\a.txt",
        r"\\?\C:\Work\..\a.txt",
        r"\\?\C:\Work\\a.txt",
        r"\\?\C:\Work\trail ",
        r"\\?\C:\Work\trail.",
        r"\\?\C:\Work\NUL",
        r"\\?\C:\Work\con.txt",
        r"\\?\C:\Work\COM1",
        r"\\?\C:\Work\lpt9.log",
        r"C:\Work\*.txt",
        r"C:\Work\file?.txt",
        r"C:\Work\a:stream",
        "relative\\a.txt",
        "C:relative.txt",
        "C:\\Work\\a\0b.txt",
        "/unix/path.txt",
    ] {
        assert!(
            matches!(enc(bad), Err(TrashError::InvalidPath(_))),
            "expected InvalidPath for {bad:?}"
        );
    }

    let max_ok = format!("C:\\{}", "a".repeat(WINDOWS_MAX_PATH_UTF16 - 3));
    assert_eq!(decode(enc(&max_ok).unwrap()), max_ok);
    let too_long = format!("C:\\{}", "a".repeat(WINDOWS_MAX_PATH_UTF16 - 2));
    assert!(matches!(enc(&too_long), Err(TrashError::InvalidPath(_))));
    let verbatim_too_long = format!(r"\\?\{too_long}");
    assert!(matches!(
        enc(&verbatim_too_long),
        Err(TrashError::InvalidPath(_))
    ));
}

#[cfg(unix)]
#[test]
fn trash_freedesktop_env_and_macos_env_resolution() {
    let os = OsStr::new;
    assert_eq!(
        resolve_freedesktop_trash_root(Some(os("/data")), Some(os("/u"))),
        Some(PathBuf::from("/data/Trash"))
    );
    // Empty or relative XDG_DATA_HOME falls back to $HOME/.local/share/Trash.
    assert_eq!(
        resolve_freedesktop_trash_root(Some(os("")), Some(os("/u"))),
        Some(PathBuf::from("/u/.local/share/Trash"))
    );
    assert_eq!(
        resolve_freedesktop_trash_root(Some(os("rel/data")), Some(os("/u"))),
        Some(PathBuf::from("/u/.local/share/Trash"))
    );
    assert_eq!(
        resolve_freedesktop_trash_root(Some(os("/data/../x")), Some(os("/u"))),
        Some(PathBuf::from("/u/.local/share/Trash"))
    );
    assert_eq!(resolve_freedesktop_trash_root(None, Some(os("rel"))), None);
    assert_eq!(resolve_freedesktop_trash_root(None, None), None);

    assert_eq!(
        resolve_macos_trash_dir(Some(os("/u"))),
        Some(PathBuf::from("/u/.Trash"))
    );
    assert_eq!(resolve_macos_trash_dir(Some(os("rel"))), None);
    assert_eq!(resolve_macos_trash_dir(None), None);
}

#[cfg(unix)]
#[test]
fn trash_freedesktop_creates_0700_dirs_encodes_trashinfo_and_handles_collisions() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new("fd-spec");
    let trash_root = tmp.path.join("Trash");
    let src_dir = tmp.path.join("my folder");
    fs::create_dir_all(&src_dir).unwrap();

    let src = src_dir.join("café #1 100%.txt");
    fs::write(&src, "payload-1").unwrap();

    let dest = move_to_trash_in_root_impl(&src, &trash_root).unwrap();
    assert_eq!(dest, trash_root.join("files").join("café #1 100%.txt"));
    assert!(!src.exists());
    assert_eq!(fs::read_to_string(&dest).unwrap(), "payload-1");

    for sub in ["files", "info"] {
        let mode = fs::symlink_metadata(trash_root.join(sub))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode & 0o077, 0, "{sub} must not be group/world accessible");
        assert_eq!(mode, 0o700, "{sub} must be created with mode 0o700");
    }

    let info_path = trash_root.join("info").join("café #1 100%.txt.trashinfo");
    let info_mode = fs::symlink_metadata(&info_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(info_mode & 0o077, 0);

    let info = fs::read_to_string(&info_path).unwrap();
    let lines: Vec<&str> = info.lines().collect();
    assert_eq!(lines.len(), 3, "unexpected trashinfo: {info:?}");
    assert!(info.ends_with('\n'));
    assert_eq!(lines[0], "[Trash Info]");
    let expected_encoded = percent_encode_trash_path(src.as_os_str().as_encoded_bytes());
    assert_eq!(lines[1], format!("Path={expected_encoded}"));
    let date = lines[2]
        .strip_prefix("DeletionDate=")
        .expect("DeletionDate line");
    assert!(is_valid_deletion_date(date), "bad DeletionDate: {date:?}");

    // Collision #2 and #3: never overwrites existing entries in `files/`.
    let dup1 = src_dir.join("dup.txt");
    fs::write(&dup1, "first").unwrap();
    let d1 = move_to_trash_in_root_impl(&dup1, &trash_root).unwrap();
    assert_eq!(d1, trash_root.join("files").join("dup.txt"));

    let dup2 = src_dir.join("dup.txt");
    fs::write(&dup2, "second").unwrap();
    let d2 = move_to_trash_in_root_impl(&dup2, &trash_root).unwrap();
    assert_eq!(d2, trash_root.join("files").join("dup.txt.2"));

    let dup3 = src_dir.join("dup.txt");
    fs::write(&dup3, "third").unwrap();
    let d3 = move_to_trash_in_root_impl(&dup3, &trash_root).unwrap();
    assert_eq!(d3, trash_root.join("files").join("dup.txt.3"));

    assert_eq!(fs::read_to_string(&d1).unwrap(), "first");
    assert_eq!(fs::read_to_string(&d2).unwrap(), "second");
    assert_eq!(fs::read_to_string(&d3).unwrap(), "third");
    assert!(trash_root.join("info").join("dup.txt.trashinfo").is_file());
    assert!(
        trash_root
            .join("info")
            .join("dup.txt.2.trashinfo")
            .is_file()
    );
    assert!(
        trash_root
            .join("info")
            .join("dup.txt.3.trashinfo")
            .is_file()
    );

    // Orphan file in `files/` without `.trashinfo` must NOT be overwritten.
    fs::write(trash_root.join("files").join("orphan.txt"), "precious").unwrap();
    let orphan_src = src_dir.join("orphan.txt");
    fs::write(&orphan_src, "new").unwrap();
    let orphan_dest = move_to_trash_in_root_impl(&orphan_src, &trash_root).unwrap();
    assert_eq!(orphan_dest, trash_root.join("files").join("orphan.txt.2"));
    assert_eq!(
        fs::read_to_string(trash_root.join("files").join("orphan.txt")).unwrap(),
        "precious"
    );
    assert_eq!(fs::read_to_string(&orphan_dest).unwrap(), "new");

    // Pre-existing `.trashinfo` without matching file must also be skipped.
    fs::write(trash_root.join("info").join("stale.txt.trashinfo"), "keep").unwrap();
    let stale_src = src_dir.join("stale.txt");
    fs::write(&stale_src, "fresh").unwrap();
    let stale_dest = move_to_trash_in_root_impl(&stale_src, &trash_root).unwrap();
    assert_eq!(stale_dest, trash_root.join("files").join("stale.txt.2"));
    assert_eq!(
        fs::read_to_string(trash_root.join("info").join("stale.txt.trashinfo")).unwrap(),
        "keep"
    );

    // Rejects trashing the trash root or its subdirectories.
    assert!(matches!(
        move_to_trash_in_root_impl(&trash_root, &trash_root),
        Err(TrashError::InvalidPath(_))
    ));
    assert!(matches!(
        move_to_trash_in_root_impl(&trash_root.join("files"), &trash_root),
        Err(TrashError::InvalidPath(_))
    ));
}

#[cfg(unix)]
#[test]
fn trash_freedesktop_cleans_up_trashinfo_on_failed_rename_and_rejects_symlink_dirs() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let mut tmp = TempDir::new("fd-fail");
    let trash_root = tmp.path.join("Trash");
    fs::create_dir_all(trash_root.join("files")).unwrap();
    fs::create_dir_all(trash_root.join("info")).unwrap();

    // Case 1: read-only `files/` triggers rename failure after `.trashinfo` reservation
    // (skip when running as a privileged user that bypasses mode 0o500).
    let files_dir = trash_root.join("files");
    fs::set_permissions(&files_dir, fs::Permissions::from_mode(0o500)).unwrap();
    tmp.restore_writable.push(files_dir.clone());
    let probe = files_dir.join("write-probe");
    if fs::write(&probe, b"x").is_err() {
        let src = tmp.path.join("cant-move.txt");
        fs::write(&src, "intact").unwrap();
        assert!(move_to_trash_in_root_impl(&src, &trash_root).is_err());
        assert_eq!(fs::read_to_string(&src).unwrap(), "intact");
        assert!(
            fs::read_dir(trash_root.join("info"))
                .unwrap()
                .next()
                .is_none(),
            "orphan .trashinfo must be removed when rename fails"
        );
    } else {
        let _ = fs::remove_file(&probe);
    }

    // Case 2: moving an ancestor directory into a trash root nested inside it fails with
    // EINVAL even as root, and must clean up the newly created `.trashinfo`.
    let parent = tmp.path.join("ancestor");
    let nested_trash = parent.join("nested-trash");
    fs::create_dir_all(&parent).unwrap();
    fs::write(parent.join("child.txt"), "stay").unwrap();
    assert!(move_to_trash_in_root_impl(&parent, &nested_trash).is_err());
    assert_eq!(
        fs::read_to_string(parent.join("child.txt")).unwrap(),
        "stay"
    );
    assert!(
        fs::read_dir(nested_trash.join("info"))
            .unwrap()
            .next()
            .is_none()
    );

    // Case 3: symlink `files` directory inside trash root is refused.
    let sym_trash = tmp.path.join("SymTrash");
    fs::create_dir_all(&sym_trash).unwrap();
    let real_target = tmp.path.join("real-files");
    fs::create_dir_all(&real_target).unwrap();
    symlink(&real_target, sym_trash.join("files")).unwrap();
    let src = tmp.path.join("item.txt");
    fs::write(&src, "keep").unwrap();
    assert!(matches!(
        move_to_trash_in_root_impl(&src, &sym_trash),
        Err(TrashError::Unavailable(_))
    ));
    assert!(src.exists());
}

#[cfg(unix)]
#[test]
fn trash_moves_symlinks_without_following_and_handles_trailing_separators() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("symlink");
    let trash_root = tmp.path.join("Trash");
    let target = tmp.path.join("target.txt");
    fs::write(&target, "do-not-delete").unwrap();

    let link = tmp.path.join("link.txt");
    symlink(&target, &link).unwrap();
    let dest = move_to_trash_in_root_impl(&link, &trash_root).unwrap();
    assert!(fs::symlink_metadata(&link).is_err());
    assert_eq!(fs::read_to_string(&target).unwrap(), "do-not-delete");
    assert!(
        fs::symlink_metadata(&dest)
            .unwrap()
            .file_type()
            .is_symlink()
    );

    // Dangling symlink is also trashed directly without reporting NotFound.
    let dangling = tmp.path.join("dangling.txt");
    symlink(tmp.path.join("never-existed"), &dangling).unwrap();
    let d_dest = move_to_trash_in_root_impl(&dangling, &trash_root).unwrap();
    assert!(fs::symlink_metadata(&dangling).is_err());
    assert!(
        fs::symlink_metadata(&d_dest)
            .unwrap()
            .file_type()
            .is_symlink()
    );

    // Trailing separator on a symlink to a directory is rejected instead of following it.
    let real_dir = tmp.path.join("real-dir");
    fs::create_dir(&real_dir).unwrap();
    let dir_link = tmp.path.join("dir-link");
    symlink(&real_dir, &dir_link).unwrap();
    let dir_link_slash = PathBuf::from(format!("{}/", dir_link.display()));
    assert!(matches!(
        move_to_trash_in_root_impl(&dir_link_slash, &trash_root),
        Err(TrashError::InvalidPath(_))
    ));
    assert!(real_dir.is_dir());
    assert!(
        fs::symlink_metadata(&dir_link)
            .unwrap()
            .file_type()
            .is_symlink()
    );

    // Trailing separator on a regular file is rejected; on a real directory it succeeds.
    let reg = tmp.path.join("reg.txt");
    fs::write(&reg, "x").unwrap();
    let reg_slash = PathBuf::from(format!("{}/", reg.display()));
    assert!(matches!(
        move_to_trash_in_root_impl(&reg_slash, &trash_root),
        Err(TrashError::InvalidPath(_))
    ));
    assert!(reg.is_file());

    let real_dir_slash = PathBuf::from(format!("{}/", real_dir.display()));
    let moved_dir = move_to_trash_in_root_impl(&real_dir_slash, &trash_root).unwrap();
    assert!(!real_dir.exists());
    assert!(moved_dir.is_dir());
}

#[cfg(unix)]
#[test]
fn trash_macos_flat_dir_uses_space_suffixes_and_cleans_up_on_failure() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("mac-flat");
    let trash_dir = tmp.path.join(".Trash");

    let f1 = tmp.path.join("doc.txt");
    fs::write(&f1, "one").unwrap();
    let d1 = move_to_trash_in_dir_impl(&f1, &trash_dir).unwrap();
    assert_eq!(d1, trash_dir.join("doc.txt"));

    let f2 = tmp.path.join("doc.txt");
    fs::write(&f2, "two").unwrap();
    let d2 = move_to_trash_in_dir_impl(&f2, &trash_dir).unwrap();
    assert_eq!(d2, trash_dir.join("doc.txt 2"));

    assert_eq!(fs::read_to_string(&d1).unwrap(), "one");
    assert_eq!(fs::read_to_string(&d2).unwrap(), "two");

    // Directory trashing and collision.
    let sub1 = tmp.path.join("folder");
    fs::create_dir(&sub1).unwrap();
    fs::write(sub1.join("a"), "1").unwrap();
    let sd1 = move_to_trash_in_dir_impl(&sub1, &trash_dir).unwrap();
    assert_eq!(sd1, trash_dir.join("folder"));

    let sub2 = tmp.path.join("folder");
    fs::create_dir(&sub2).unwrap();
    fs::write(sub2.join("b"), "2").unwrap();
    let sd2 = move_to_trash_in_dir_impl(&sub2, &trash_dir).unwrap();
    assert_eq!(sd2, trash_dir.join("folder 2"));
    assert_eq!(fs::read_to_string(sd1.join("a")).unwrap(), "1");
    assert_eq!(fs::read_to_string(sd2.join("b")).unwrap(), "2");

    // Symlink trashed without following target.
    let target = tmp.path.join("keep.txt");
    fs::write(&target, "safe").unwrap();
    let link = tmp.path.join("alias");
    symlink(&target, &link).unwrap();
    let ld = move_to_trash_in_dir_impl(&link, &trash_dir).unwrap();
    assert!(fs::symlink_metadata(&ld).unwrap().file_type().is_symlink());
    assert_eq!(fs::read_to_string(&target).unwrap(), "safe");

    // Ancestor dir rename failure cleans up its empty reserved slot.
    let parent = tmp.path.join("anc");
    let nested = parent.join("trash");
    fs::create_dir_all(&parent).unwrap();
    assert!(move_to_trash_in_dir_impl(&parent, &nested).is_err());
    assert!(fs::read_dir(&nested).unwrap().next().is_none());
}
