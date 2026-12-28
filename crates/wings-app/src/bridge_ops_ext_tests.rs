//! Unit tests for `crate::bridge_ops_ext` (`W3-E` filesystem and staging handlers).

use super::*;
use crate::install_test_guards;
use std::sync::atomic::{AtomicU64, Ordering};

static DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("wings-bext-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn test_scope(blocked: &[PathBuf]) -> FileScopeContext {
    scope_context(blocked)
}

#[test]
fn bridge_ops_ext_sanitize_workspace_cwd_validates_and_falls_back() {
    let root = TempDir::new("cwd");
    let work = root.path().join("work");
    let def = root.path().join("default");
    let home = root.path().join("home");
    for d in [&work, &def, &home] {
        fs::create_dir_all(d).unwrap();
    }
    let work_c = fs::canonicalize(&work).unwrap();
    let def_c = fs::canonicalize(&def).unwrap();
    let home_c = fs::canonicalize(&home).unwrap();

    assert_eq!(
        sanitize_workspace_cwd_with(Some(&work.to_string_lossy()), Some(&def), Some(&home)),
        json!({ "cwd": work_c.to_string_lossy(), "sanitized": false })
    );
    assert_eq!(
        sanitize_workspace_cwd_with(None, Some(&def), Some(&home)),
        json!({ "cwd": def_c.to_string_lossy(), "sanitized": false })
    );
    assert_eq!(
        sanitize_workspace_cwd_with(Some("   "), None, Some(&home)),
        json!({ "cwd": home_c.to_string_lossy(), "sanitized": false })
    );
    assert_eq!(
        sanitize_workspace_cwd_with(
            Some(&root.path().join("missing").to_string_lossy()),
            Some(&def),
            Some(&home)
        ),
        json!({ "cwd": def_c.to_string_lossy(), "sanitized": true })
    );
    assert_eq!(
        sanitize_workspace_cwd_with(Some("/tmp/bad\0path"), Some(&def), Some(&home)),
        json!({ "cwd": def_c.to_string_lossy(), "sanitized": true })
    );
    assert_eq!(
        sanitize_workspace_cwd_with(Some("relative/path"), None, Some(&home)),
        json!({ "cwd": home_c.to_string_lossy(), "sanitized": true })
    );
}

#[test]
fn bridge_ops_ext_trash_path_checks_bounds_and_moves_only_safe_entries() {
    let root = TempDir::new("trash");
    let blocked_dir = root.path().join("hermes-secret");
    fs::create_dir_all(&blocked_dir).unwrap();
    let secret = blocked_dir.join("config.yaml");
    fs::write(&secret, b"x").unwrap();
    let dot_env = root.path().join(".env");
    fs::write(&dot_env, b"K=1").unwrap();
    let target = root.path().join("note.txt");
    fs::write(&target, b"hello").unwrap();

    let blocked = vec![blocked_dir.clone()];
    let ctx = test_scope(&blocked);

    for bad in [
        "",
        "rel.txt",
        "/",
        &format!("{}/../note.txt", root.path().display()),
        &format!("{}/", target.display()),
        &format!("{}\0", target.display()),
        &root.path().join("missing.txt").to_string_lossy(),
        &secret.to_string_lossy(),
        &dot_env.to_string_lossy(),
    ] {
        let mut called = false;
        let res = trash_path_with(&[json!(bad)], &ctx, &blocked, |_| {
            called = true;
            Ok(())
        });
        assert_eq!(res["ok"], false, "expected refusal for {bad:?}: {res}");
        assert!(!called, "mover must not run for {bad:?}");
    }

    #[cfg(unix)]
    {
        let link_dir = root.path().join("link-to-secret");
        std::os::unix::fs::symlink(&blocked_dir, &link_dir).unwrap();
        let res = trash_path_with(
            &[json!(link_dir.join("config.yaml").to_string_lossy())],
            &ctx,
            &blocked,
            |_| Ok(()),
        );
        assert_eq!(res["ok"], false, "{res}");
    }

    #[cfg(target_os = "linux")]
    {
        let trash_root = root.path().join("Trash");
        let res = trash_path_with(&[json!(target.to_string_lossy())], &ctx, &blocked, |p| {
            trash::move_to_trash_in_root(p, &trash_root)
                .map(|_| ())
                .map_err(|e| e.to_string())
        });
        assert_eq!(res, json!({ "ok": true }));
        assert!(!target.exists());
        assert!(trash_root.join("files/note.txt").exists());
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut moved = None;
        let res = trash_path_with(&[json!(target.to_string_lossy())], &ctx, &blocked, |p| {
            moved = Some(p.to_path_buf());
            Ok(())
        });
        assert_eq!(res, json!({ "ok": true }));
        assert_eq!(moved, Some(fs::canonicalize(&target).unwrap()));
    }
}

#[test]
fn bridge_ops_ext_rename_and_write_enforce_same_dir_no_overwrite_and_guards() {
    let root = TempDir::new("rw");
    let blocked_dir = root.path().join("protected");
    fs::create_dir_all(&blocked_dir).unwrap();
    let blocked = vec![blocked_dir.clone()];
    let ctx = test_scope(&blocked);

    let file = root.path().join("draft.md");
    let written = write_text_file_in_ctx(&file.to_string_lossy(), "v1", &ctx, &blocked);
    let canon_file = fs::canonicalize(&file).unwrap();
    assert_eq!(written, json!({ "path": canon_file.to_string_lossy() }));
    assert_eq!(fs::read_to_string(&file).unwrap(), "v1");

    #[cfg(unix)]
    {
        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let link = root.path().join("sym.md");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert_eq!(
            write_text_file_in_ctx(&link.to_string_lossy(), "x", &ctx, &blocked)["ok"],
            false
        );
    }

    assert_eq!(
        write_text_file_in_ctx(&root.path().to_string_lossy(), "x", &ctx, &blocked)["ok"],
        false
    );
    assert_eq!(
        write_text_file_in_ctx(
            &blocked_dir.join("out.txt").to_string_lossy(),
            "x",
            &ctx,
            &blocked
        )["ok"],
        false
    );
    assert_eq!(
        write_text_file_in_ctx(
            &root.path().join(".env").to_string_lossy(),
            "SECRET=1",
            &ctx,
            &blocked
        )["ok"],
        false
    );
    let huge = "a".repeat(MAX_WRITE_TEXT_BYTES + 1);
    assert_eq!(
        write_text_file_in_ctx(&file.to_string_lossy(), &huge, &ctx, &blocked)["ok"],
        false
    );

    let existing = root.path().join("taken.md");
    fs::write(&existing, b"keep").unwrap();
    assert_eq!(
        rename_path_in_ctx(&file.to_string_lossy(), "taken.md", &ctx, &blocked)["ok"],
        false
    );
    assert_eq!(fs::read_to_string(&existing).unwrap(), "keep");

    for bad_name in ["", ".", "..", "a/b", "a\\b", "bad\0", ".env"] {
        assert_eq!(
            rename_path_in_ctx(&file.to_string_lossy(), bad_name, &ctx, &blocked)["ok"],
            false,
            "bad name {bad_name:?}"
        );
    }
    assert_eq!(
        rename_path_in_ctx(&file.to_string_lossy(), "draft.md", &ctx, &blocked),
        json!({ "path": canon_file.to_string_lossy() })
    );
    let renamed = rename_path_in_ctx(&file.to_string_lossy(), "final.md", &ctx, &blocked);
    let final_path = root.path().join("final.md");
    assert_eq!(
        renamed,
        json!({ "path": fs::canonicalize(&final_path).unwrap().to_string_lossy() })
    );
    assert!(!file.exists() && fs::read_to_string(&final_path).unwrap() == "v1");
}

#[test]
fn bridge_ops_ext_save_image_and_pasted_text_validate_magic_and_bounds() {
    let root = TempDir::new("stage");
    let img_dir = root.path().join("imgs");
    let txt_dir = root.path().join("txt");

    // 8-byte PNG signature: 89 50 4E 47 0D 0A 1A 0A -> base64 "iVBORw0KGgo="
    let ok_img = save_image_buffer_in(&img_dir, &[json!("iVBORw0KGgo="), json!(".PNG")]);
    let saved_img = PathBuf::from(ok_img.as_str().expect("saved png path"));
    assert!(saved_img.exists());
    assert_eq!(saved_img.extension().and_then(|e| e.to_str()), Some("png"));
    assert_eq!(fs::read(&saved_img).unwrap(), b"\x89PNG\r\n\x1a\n");

    // JPEG magic FF D8 FF E0 -> base64 "/9j/4A=="; ".jpeg" normalizes to ".jpg".
    let ok_jpg = save_image_buffer_in(&img_dir, &[json!("/9j/4A=="), json!("jpeg")]);
    let saved_jpg = PathBuf::from(ok_jpg.as_str().expect("saved jpg path"));
    assert_eq!(saved_jpg.extension().and_then(|e| e.to_str()), Some("jpg"));

    // Spoofed text bytes claiming PNG, wrong extension, SVG/HTML, data URL, invalid base64.
    for (b64, ext) in [
        ("aGVsbG8=", "png"),
        ("iVBORw0KGgo=", "jpg"),
        ("iVBORw0KGgo=", "svg"),
        ("PHN2Zy8+", "html"),
        ("data:image/png;base64,iVBORw0KGgo=", "png"),
        ("not!valid!b64", "png"),
        ("", "png"),
    ] {
        let res = save_image_buffer_in(&img_dir, &[json!(b64), json!(ext)]);
        assert_eq!(
            res["ok"], false,
            "expected refusal for ({b64}, {ext}): {res}"
        );
    }

    let ok_txt = save_pasted_text_in(&txt_dir, &[json!("line 1\nline 2")]);
    let saved_txt = PathBuf::from(ok_txt.as_str().expect("saved txt path"));
    assert_eq!(fs::read_to_string(&saved_txt).unwrap(), "line 1\nline 2");
    assert_eq!(save_pasted_text_in(&txt_dir, &[json!("")])["ok"], false);
    assert_eq!(save_pasted_text_in(&txt_dir, &[json!("a\0b")])["ok"], false);
    let too_big = "x".repeat(MAX_PASTED_TEXT_BYTES + 1);
    assert_eq!(
        save_pasted_text_in(&txt_dir, &[json!(too_big)])["ok"],
        false
    );
}

#[test]
fn request_microphone_access_matches_desktop_and_denies_under_test_guards() {
    install_test_guards();
    assert_eq!(request_microphone_access_for(true, false), json!(false));
    assert_eq!(request_microphone_access_for(true, true), json!(false));
    assert_eq!(request_microphone_access_for(false, false), json!(true));
    assert_eq!(
        request_microphone_access_for(false, true),
        json!({ "delegateToMedia": true })
    );
    let up = GatewayPortalUpstream::offline();
    assert_eq!(
        up.handle_bridge_call("requestMicrophoneAccess", &[]),
        Some(json!(false))
    );
}

#[test]
fn bridge_ops_ext_respects_isolation_and_preserves_existing_fallthroughs() {
    install_test_guards();
    let up = GatewayPortalUpstream::offline();
    assert_eq!(
        up.handle_bridge_call("sanitizeWorkspaceCwd", &[json!("/tmp/x")]),
        Some(json!({ "cwd": "/tmp/x", "sanitized": false }))
    );
    assert_eq!(
        up.handle_bridge_call("trashPath", &[json!("/tmp/x")])
            .unwrap()["ok"],
        false
    );
    assert_eq!(
        up.handle_bridge_call("renamePath", &[json!("/tmp/x"), json!("y")])
            .unwrap()["ok"],
        false
    );
    assert_eq!(
        up.handle_bridge_call("writeTextFile", &[json!("/tmp/x"), json!("z")])
            .unwrap()["ok"],
        false
    );
    assert_eq!(
        up.handle_bridge_call("saveImageBuffer", &[json!("iVBORw0KGgo="), json!("png")])
            .unwrap()["ok"],
        false
    );
    assert_eq!(
        up.handle_bridge_call("savePastedText", &[json!("hi")])
            .unwrap()["ok"],
        false
    );
    // Fallthrough preserved: spellcheckDictionary answers false under isolation.
    assert_eq!(
        up.handle_bridge_call("spellcheckDictionary", &[json!("add"), json!("wings")]),
        Some(json!(false))
    );
    assert_eq!(up.handle_bridge_call("unknownBridgeOp", &[]), None);
}

#[cfg(unix)]
#[test]
fn bridge_ops_ext_preserves_trailing_space_paths_without_touching_siblings() {
    let root = TempDir::new("trailing-space");
    let canon_root = fs::canonicalize(root.path()).unwrap();
    let plain = root.path().join("note");
    let spaced = root.path().join("note ");
    fs::write(&plain, b"keep").unwrap();
    fs::write(&spaced, b"spaced").unwrap();
    let blocked = Vec::new();
    let ctx = test_scope(&blocked);

    // writeTextFile targets the trailing-space file, never its trimmed sibling.
    let wrote = write_text_file_in_ctx(&spaced.to_string_lossy(), "updated", &ctx, &blocked);
    assert_eq!(
        wrote,
        json!({ "path": canon_root.join("note ").to_string_lossy() })
    );
    assert_eq!(fs::read_to_string(&spaced).unwrap(), "updated");
    assert_eq!(fs::read_to_string(&plain).unwrap(), "keep");

    // renamePath moves only the trailing-space file.
    let renamed = rename_path_in_ctx(&spaced.to_string_lossy(), "renamed", &ctx, &blocked);
    assert_eq!(
        renamed,
        json!({ "path": canon_root.join("renamed").to_string_lossy() })
    );
    assert!(!spaced.exists());
    assert_eq!(
        fs::read_to_string(root.path().join("renamed")).unwrap(),
        "updated"
    );
    assert_eq!(fs::read_to_string(&plain).unwrap(), "keep");

    // Missing trailing-space path fails instead of falling back to "note".
    let mut called = false;
    let missing_trash = trash_path_with(&[json!(spaced.to_string_lossy())], &ctx, &blocked, |_| {
        called = true;
        Ok(())
    });
    assert_eq!(missing_trash["ok"], false);
    assert!(!called);
    assert_eq!(
        rename_path_in_ctx(&spaced.to_string_lossy(), "other", &ctx, &blocked)["ok"],
        false
    );
    assert_eq!(fs::read_to_string(&plain).unwrap(), "keep");

    // trashPath passes the exact trailing-space path to mover.
    fs::write(&spaced, b"trash-me").unwrap();
    let mut moved = None;
    let trashed = trash_path_with(&[json!(spaced.to_string_lossy())], &ctx, &blocked, |p| {
        moved = Some(p.to_path_buf());
        Ok(())
    });
    assert_eq!(trashed, json!({ "ok": true }));
    assert_eq!(moved, Some(canon_root.join("note ")));
    assert_eq!(fs::read_to_string(&plain).unwrap(), "keep");

    // Whitespace-only, leading space, and trailing control chars are rejected.
    for bad in [
        "   ".to_owned(),
        format!(" {}", plain.display()),
        format!("{}\t", plain.display()),
        format!("{}\n", plain.display()),
    ] {
        let mut ran = false;
        assert_eq!(
            trash_path_with(&[json!(bad)], &ctx, &blocked, |_| {
                ran = true;
                Ok(())
            })["ok"],
            false,
            "expected trash refusal for {bad:?}"
        );
        assert!(!ran);
        assert_eq!(
            write_text_file_in_ctx(&bad, "x", &ctx, &blocked)["ok"],
            false,
            "expected write refusal for {bad:?}"
        );
        assert_eq!(
            rename_path_in_ctx(&bad, "x", &ctx, &blocked)["ok"],
            false,
            "expected rename refusal for {bad:?}"
        );
    }
    assert_eq!(fs::read_to_string(&plain).unwrap(), "keep");
}

#[cfg(unix)]
#[test]
fn bridge_ops_ext_write_text_file_preserves_existing_unix_mode_and_uses_0600_for_new() {
    let root = TempDir::new("mode");
    let blocked = Vec::new();
    let ctx = test_scope(&blocked);

    let fresh = root.path().join("fresh.sh");
    assert!(
        write_text_file_in_ctx(&fresh.to_string_lossy(), "#!/bin/sh\n", &ctx, &blocked)["path"]
            .is_string()
    );
    assert_eq!(
        fs::metadata(&fresh).unwrap().permissions().mode() & 0o777,
        0o600
    );

    for expected_mode in [0o755, 0o644, 0o444] {
        let path = root.path().join(format!("file-{expected_mode:o}.sh"));
        fs::write(&path, b"old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(expected_mode)).unwrap();
        let res = write_text_file_in_ctx(&path.to_string_lossy(), "new", &ctx, &blocked);
        assert!(res["path"].is_string(), "mode {expected_mode:o}: {res}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            expected_mode,
            "expected mode {expected_mode:o} to be preserved"
        );
        if expected_mode == 0o444 {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
    }
}
