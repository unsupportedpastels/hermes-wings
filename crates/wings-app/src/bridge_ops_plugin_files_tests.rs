use super::*;
use crate::install_test_guards;
use PluginFileAccess::{Read, ReadWrite};
use PluginFileOp as O;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct Sandbox {
    root: PathBuf,
    cfg: PathBuf,
    hermes: PathBuf,
    vault: PathBuf,
    outside: PathBuf,
}
impl Sandbox {
    fn new(tag: &str) -> Self {
        install_test_guards();
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let raw = std::env::temp_dir().join(format!("wings-pf-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&raw);
        fs::create_dir_all(&raw).unwrap();
        let root = fs::canonicalize(&raw).unwrap();
        let (cfg, hermes, vault, outside) = (
            root.join("cfg"),
            root.join("home").join(".hermes"),
            root.join("home").join("Vault"),
            root.join("outside"),
        );
        for d in [&hermes, &vault, &outside] {
            fs::create_dir_all(d).unwrap();
        }
        Self {
            root,
            cfg,
            hermes,
            vault,
            outside,
        }
    }
    fn store(&self) -> PluginFileGrantsStore {
        PluginFileGrantsStore::with_protected_roots(self.cfg.clone(), vec![self.hermes.clone()])
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run(s: &PluginFileGrantsStore, pid: &str, gid: &str, op: O) -> Res<Value> {
    execute_plugin_file_op(s, pid, gid, &op)
}
fn ipc(s: &PluginFileGrantsStore, pid: &str, req: Value) -> Value {
    handle_plugin_files_op(s, &[json!(pid), req])
}
fn ecode(s: &PluginFileGrantsStore, pid: &str, gid: &str, op: O) -> &'static str {
    run(s, pid, gid, op).unwrap_err().code
}
fn wt(p: &str, t: &str, ex: bool) -> O {
    O::WriteText {
        path: p.into(),
        text: t.into(),
        exclusive: ex,
    }
}

#[test]
fn plugin_files_grant_persistence_reload_and_revoke() {
    let sb = Sandbox::new("persist");
    let store = sb.store();
    assert!(PluginFileGrantsStore::open_default().is_none());
    assert!(list_grants(&store, "plexus").unwrap().is_empty());

    let g = add_grant(&store, "plexus", &sb.vault, ReadWrite).unwrap();
    assert_eq!(
        (g.plugin_id.as_str(), g.root.as_path(), g.id.len()),
        ("plexus", sb.vault.as_path(), 16)
    );
    assert!(sb.cfg.join(GRANTS_FILE_NAME).is_file());
    assert_eq!(
        add_grant(&store, "plexus", &sb.vault, ReadWrite)
            .unwrap()
            .id,
        g.id
    );

    let ro = add_grant(&store, "plexus", &sb.vault, Read).unwrap();
    assert_eq!((ro.id.as_str(), ro.access), (g.id.as_str(), Read));

    let reloaded = sb.store();
    assert_eq!(list_grants(&reloaded, "plexus").unwrap(), vec![ro]);
    assert!(list_grants(&reloaded, "other").unwrap().is_empty());

    let rows = handle_plugin_files_grants(&reloaded, &[json!("plexus")]);
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(
        (&rows[0]["id"], &rows[0]["name"]),
        (&json!(g.id), &json!("Vault"))
    );
    assert_eq!(rows[0]["path"], sb.vault.to_string_lossy().as_ref());
    assert!(rows[0]["grantedAt"].as_str().unwrap().ends_with('Z'));

    assert_eq!(revoke_grant(&reloaded, "other", Some(&g.id)).unwrap(), 0);
    assert_eq!(
        revoke_grant(&reloaded, "plexus", Some("0000000000000000")).unwrap(),
        0
    );
    assert_eq!(
        handle_plugin_files_revoke(&reloaded, &[json!("plexus"), json!(g.id)]),
        json!({ "ok": true, "removed": 1 })
    );
    assert!(list_grants(&sb.store(), "plexus").unwrap().is_empty());

    let v2 = sb.root.join("vault2");
    fs::create_dir(&v2).unwrap();
    add_grant(&store, "plexus", &sb.vault, Read).unwrap();
    add_grant(&store, "plexus", &v2, ReadWrite).unwrap();
    assert_eq!(revoke_grant(&store, "plexus", None).unwrap(), 2);
    assert!(list_grants(&sb.store(), "plexus").unwrap().is_empty());

    // Corrupt JSON fails closed to empty list.
    fs::write(store.grants_path(), b"{not-json").unwrap();
    assert!(list_grants(&sb.store(), "plexus").unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn plugin_files_store_file_is_0600_and_refuses_symlink_store() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let sb = Sandbox::new("mode");
    let store = sb.store();
    add_grant(&store, "plexus", &sb.vault, ReadWrite).unwrap();
    let mode = fs::symlink_metadata(store.grants_path())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    fs::remove_file(store.grants_path()).unwrap();
    symlink(sb.outside.join("decoy.json"), store.grants_path()).unwrap();
    assert_eq!(
        list_grants(&sb.store(), "plexus").unwrap_err().code,
        "io-error"
    );
}

#[test]
fn plugin_files_happy_paths_and_trash_config() {
    let sb = Sandbox::new("happy");
    let trashed = Arc::new(Mutex::new(Vec::new()));
    let tr_ref = Arc::clone(&trashed);
    let store = sb.store().with_trash_handler(Arc::new(move |p| {
        tr_ref.lock().unwrap().push(p.to_path_buf());
        fs::remove_file(p)
    }));
    let id = add_grant(&store, "plexus", &sb.vault, ReadWrite)
        .unwrap()
        .id;
    let id = id.as_str();

    assert_eq!(
        run(
            &store,
            "plexus",
            id,
            O::Mkdir {
                path: "notes/sub".into(),
                recursive: true
            }
        )
        .unwrap(),
        json!({ "ok": true, "path": "notes/sub" })
    );
    let wr = ipc(
        &store,
        "plexus",
        json!({ "op": "writeText", "folder": id, "path": "notes/a.md", "text": "hello" }),
    );
    assert_eq!(
        (&wr["ok"], &wr["path"], &wr["size"]),
        (&json!(true), &json!("notes/a.md"), &json!(5))
    );
    assert_eq!(
        ipc(
            &store,
            "plexus",
            json!({ "op": "writeText", "folder": id, "path": "notes/a.md", "text": "x", "exclusive": true })
        )["error"],
        "exists"
    );
    assert_eq!(
        ipc(
            &store,
            "plexus",
            json!({ "op": "writeText", "folder": id, "path": "notes/a.md", "text": "hi!" })
        )["size"],
        3
    );
    assert_eq!(
        ipc(
            &store,
            "plexus",
            json!({ "op": "readText", "folder": id, "path": "notes/a.md" })
        )["text"],
        "hi!"
    );

    fs::write(sb.vault.join("pic.png"), [0x89, 0x50, 0x4e, 0x47, 0, 1, 2]).unwrap();
    assert_eq!(
        ipc(
            &store,
            "plexus",
            json!({ "op": "readText", "folder": id, "path": "pic.png" })
        )["error"],
        "binary"
    );
    assert_eq!(
        ipc(
            &store,
            "plexus",
            json!({ "op": "readDataUrl", "folder": id, "path": "pic.png" })
        ),
        json!({ "ok": true, "url": "data:image/png;base64,iVBORwABAg==" })
    );

    let st = run(
        &store,
        "plexus",
        id,
        O::Stat {
            path: "notes/a.md".into(),
        },
    )
    .unwrap();
    assert_eq!(
        (&st["exists"], &st["isDirectory"], &st["size"]),
        (&json!(true), &json!(false), &json!(3))
    );
    assert_eq!(
        run(
            &store,
            "plexus",
            id,
            O::Stat {
                path: "nope.md".into()
            }
        )
        .unwrap(),
        json!({ "ok": true, "exists": false })
    );

    let ls = run(
        &store,
        "plexus",
        id,
        O::List {
            path: "notes".into(),
        },
    )
    .unwrap();
    let names: Vec<_> = ls["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["name"].as_str())
        .collect();
    assert_eq!(ls["truncated"], false);
    assert!(names.contains(&"a.md") && names.contains(&"sub"));

    assert_eq!(
        ipc(
            &store,
            "plexus",
            json!({ "op": "rename", "folder": id, "path": "notes/a.md", "name": "b.md" })
        ),
        json!({ "ok": true, "path": "notes/b.md" })
    );
    assert_eq!(
        ipc(
            &store,
            "plexus",
            json!({ "op": "rename", "folder": id, "path": "notes/b.md", "name": ".env" })
        )["error"],
        "sensitive-file"
    );
    assert_eq!(
        ipc(
            &store,
            "plexus",
            json!({ "op": "rename", "folder": id, "path": "notes/b.md", "name": "a/c" })
        )["error"],
        "invalid-path"
    );
    assert_eq!(
        ipc(
            &store,
            "plexus",
            json!({ "op": "trash", "folder": id, "path": "notes/b.md" })
        ),
        json!({ "ok": true })
    );
    assert_eq!(
        trashed.lock().unwrap().as_slice(),
        &[sb.vault.join("notes").join("b.md")]
    );

    run(
        &store,
        "plexus",
        id,
        O::Delete {
            path: "pic.png".into(),
            recursive: false,
        },
    )
    .unwrap();
    run(
        &store,
        "plexus",
        id,
        O::Delete {
            path: "notes".into(),
            recursive: true,
        },
    )
    .unwrap();
    assert!(!sb.vault.join("pic.png").exists() && !sb.vault.join("notes").exists());

    fs::write(sb.vault.join("keep.txt"), "keep").unwrap();
    assert_eq!(
        ecode(
            &sb.store(),
            "plexus",
            id,
            O::Trash {
                path: "keep.txt".into()
            }
        ),
        "io-error"
    );
    assert!(sb.vault.join("keep.txt").exists());
}

#[test]
fn plugin_files_read_only_wrong_plugin_and_unknown_op() {
    let sb = Sandbox::new("ro");
    let store = sb.store();
    fs::write(sb.vault.join("f.txt"), "ok").unwrap();
    let id = add_grant(&store, "plexus", &sb.vault, Read).unwrap().id;
    let id = id.as_str();
    assert!(
        run(
            &store,
            "plexus",
            id,
            O::ReadText {
                path: "f.txt".into()
            }
        )
        .is_ok()
    );

    for op in [
        wt("w.txt", "x", false),
        O::Mkdir {
            path: "d".into(),
            recursive: false,
        },
        O::Delete {
            path: "f.txt".into(),
            recursive: false,
        },
        O::Rename {
            path: "f.txt".into(),
            name: "g.txt".into(),
        },
        O::Trash {
            path: "f.txt".into(),
        },
    ] {
        assert_eq!(ecode(&store, "plexus", id, op), "read-only");
    }
    assert_eq!(
        ecode(&store, "intruder", id, O::List { path: "".into() }),
        "not-granted"
    );
    assert_eq!(
        ipc(
            &store,
            "plexus",
            json!({ "op": "unlink", "folder": id, "path": "f.txt" })
        )["error"],
        "invalid-op"
    );
    assert_eq!(
        ipc(
            &store,
            "plexus",
            json!({ "op": "delete", "folder": id, "path": "f.txt" })
        )["error"],
        "invalid-op"
    );
    for bad_id in ["", "../bad", ".dot", "trail.", "con", "NUL.txt", "a/b"] {
        assert_eq!(
            validate_plugin_id(bad_id).unwrap_err().code,
            "invalid-plugin",
            "{bad_id}"
        );
    }
}

#[test]
fn plugin_files_rejects_traversal_root_delete_oversized_and_sensitive() {
    let sb = Sandbox::new("sec");
    let store = sb.store();
    let (ssh, gnupg, aws, skills) = (
        sb.root.join("home").join(".ssh"),
        sb.root.join("home").join(".gnupg"),
        sb.root.join("home").join(".aws"),
        sb.hermes.join("skills"),
    );
    for d in [&ssh, &gnupg, &aws, &skills, &sb.cfg] {
        fs::create_dir_all(d).unwrap();
    }
    for bad in [
        &sb.hermes,
        &skills,
        &sb.root.join("home"),
        &sb.cfg,
        &ssh,
        &gnupg,
        &aws,
    ] {
        assert_eq!(
            add_grant(&store, "plexus", bad, ReadWrite)
                .unwrap_err()
                .code,
            "protected",
            "{bad:?}"
        );
    }
    #[cfg(unix)]
    for sys in ["/", "/proc", "/sys", "/dev"] {
        if Path::new(sys).exists() {
            assert_eq!(
                add_grant(&store, "plexus", Path::new(sys), ReadWrite)
                    .unwrap_err()
                    .code,
                "protected",
                "{sys}"
            );
        }
    }
    let file = sb.outside.join("notadir.txt");
    fs::write(&file, "x").unwrap();
    for bad in [
        Path::new(""),
        sb.outside.join("missing").as_path(),
        file.as_path(),
    ] {
        assert_eq!(
            add_grant(&store, "plexus", bad, Read).unwrap_err().code,
            "not-a-directory"
        );
    }

    let g = add_grant(&store, "plexus", &sb.vault, ReadWrite).unwrap();
    let id = g.id.as_str();
    let abs_trav = format!("{}/../outside", sb.vault.display());
    for bad in [
        "../out",
        "a/../../out",
        "a\0b",
        "C:\\Windows\\win.ini",
        "\\\\srv\\sh\\x",
        "\\\\?\\UNC\\srv\\sh\\x",
        "\\\\.\\C:\\x",
        "\\\\?\\GLOBALROOT\\x",
        "//srv/sh/x",
        ".env/..namedfork/data",
        "/etc/passwd",
        &abs_trav,
    ] {
        assert!(validate_grant_path(&g, bad).is_err(), "{bad:?}");
        assert!(run(&store, "plexus", id, O::Stat { path: bad.into() }).is_err());
    }
    let abs_ok = sb.vault.join("ok.txt").to_string_lossy().into_owned();
    assert_eq!(
        validate_grant_path(&g, &abs_ok).unwrap(),
        sb.vault.join("ok.txt")
    );
    #[cfg(windows)]
    if let Some(p) = guards::strip_windows_verbatim_drive(&abs_ok) {
        assert_eq!(validate_grant_path(&g, p).unwrap(), sb.vault.join("ok.txt"));
    }
    assert_eq!(
        validate_grant_path(&g, "sub/new.txt").unwrap(),
        sb.vault.join("sub").join("new.txt")
    );
    assert_eq!(
        ecode(&store, "plexus", id, O::Stat { path: abs_ok }),
        "invalid-path"
    );

    for r in ["", ".", "./"] {
        assert_eq!(
            ecode(
                &store,
                "plexus",
                id,
                O::Delete {
                    path: r.into(),
                    recursive: true
                }
            ),
            "invalid-path"
        );
        assert_eq!(
            ecode(&store, "plexus", id, O::Trash { path: r.into() }),
            "invalid-path"
        );
        assert_eq!(
            ecode(
                &store,
                "plexus",
                id,
                O::Rename {
                    path: r.into(),
                    name: "x".into()
                }
            ),
            "invalid-path"
        );
    }
    fs::write(sb.vault.join(".env"), "KEY=val").unwrap();
    assert_eq!(
        ecode(
            &store,
            "plexus",
            id,
            O::ReadText {
                path: ".env".into()
            }
        ),
        "sensitive-file"
    );
    assert_eq!(
        ecode(&store, "plexus", id, wt("id_ed25519", "k", false)),
        "sensitive-file"
    );
    assert_eq!(
        ecode(&store, "plexus", id, wt("id_r\u{017f}a", "k", false)),
        "sensitive-file"
    );
    assert_eq!(
        ecode(
            &store,
            "plexus",
            id,
            O::Mkdir {
                path: ".ssh/sub".into(),
                recursive: true
            }
        ),
        "sensitive-file"
    );

    assert_eq!(
        ecode(
            &store,
            "plexus",
            id,
            wt("big.txt", &"x".repeat(TEXT_MAX_BYTES + 1), false)
        ),
        "too-large"
    );
    fs::File::create(sb.vault.join("huge.bin"))
        .unwrap()
        .set_len(DATA_URL_MAX_BYTES as u64 + 1)
        .unwrap();
    assert_eq!(
        ecode(
            &store,
            "plexus",
            id,
            O::ReadText {
                path: "huge.bin".into()
            }
        ),
        "too-large"
    );
    assert_eq!(
        ecode(
            &store,
            "plexus",
            id,
            O::ReadDataUrl {
                path: "huge.bin".into()
            }
        ),
        "too-large"
    );
}

#[cfg(unix)]
#[test]
fn plugin_files_symlinks_hardlinks_data_folder_and_request() {
    use std::os::unix::fs::symlink;
    let sb = Sandbox::new("sym");
    let store = sb.store();
    let secret = sb.outside.join("secret.txt");
    fs::write(&secret, "top-secret").unwrap();
    let link_home = sb.root.join("innocent");
    symlink(&sb.hermes, &link_home).unwrap();
    assert_eq!(
        add_grant(&store, "plexus", &link_home, ReadWrite)
            .unwrap_err()
            .code,
        "protected"
    );

    let g = add_grant(&store, "plexus", &sb.vault, ReadWrite).unwrap();
    let id = g.id.as_str();
    symlink(&secret, sb.vault.join("esc_file")).unwrap();
    symlink(&sb.outside, sb.vault.join("esc_dir")).unwrap();
    symlink(sb.outside.join("never"), sb.vault.join("dangling")).unwrap();
    fs::hard_link(&secret, sb.vault.join("hard")).unwrap();
    fs::write(sb.vault.join("in.txt"), "ok").unwrap();
    symlink(sb.vault.join("in.txt"), sb.vault.join("in_link")).unwrap();

    for op in [
        O::ReadText {
            path: "esc_file".into(),
        },
        O::ReadDataUrl {
            path: "esc_file".into(),
        },
        wt("esc_file", "bad", false),
        wt("esc_dir/new.txt", "bad", false),
        wt("dangling", "bad", false),
        O::Delete {
            path: "esc_file".into(),
            recursive: false,
        },
        O::Mkdir {
            path: "esc_dir/sub".into(),
            recursive: true,
        },
    ] {
        assert_eq!(ecode(&store, "plexus", id, op), "outside-folder");
    }
    assert_eq!(
        ecode(
            &store,
            "plexus",
            id,
            O::ReadText {
                path: "hard".into()
            }
        ),
        "protected"
    );
    assert_eq!(
        validate_grant_path(&g, "esc_dir/nested/new.txt")
            .unwrap_err()
            .code,
        "outside-folder"
    );
    assert_eq!(
        validate_grant_path(&g, "dangling").unwrap_err().code,
        "outside-folder"
    );
    assert_eq!(fs::read_to_string(&secret).unwrap(), "top-secret");
    assert!(!sb.outside.join("new.txt").exists() && !sb.outside.join("never").exists());
    let vssh = sb.vault.join(".ssh");
    fs::create_dir(&vssh).unwrap();
    symlink(&vssh, sb.vault.join("alias")).unwrap();
    for recursive in [false, true] {
        let op = O::Mkdir {
            path: "alias/sub".into(),
            recursive,
        };
        assert_eq!(ecode(&store, "plexus", id, op), "sensitive-file");
    }
    assert!(!vssh.join("sub").exists());

    let ls = run(&store, "plexus", id, O::List { path: "".into() }).unwrap();
    let names: Vec<_> = ls["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["name"].as_str())
        .collect();
    assert!(
        names.contains(&"in.txt")
            && names.contains(&"in_link")
            && !names.contains(&"esc_file")
            && !names.contains(&"dangling")
    );

    for (pid, txt) in [("plexus", "lower"), ("Plexus", "upper")] {
        run(&store, pid, PLUGIN_DATA_FOLDER, wt("who.txt", txt, false)).unwrap();
        assert_eq!(
            run(
                &store,
                pid,
                PLUGIN_DATA_FOLDER,
                O::ReadText {
                    path: "who.txt".into()
                }
            )
            .unwrap()["text"],
            txt
        );
    }
    assert!(sb.cfg.join("plugin-files").join("data").is_dir());

    let prompt = prepare_plugin_files_request(&[
        json!("plexus"),
        json!({ "title": "T".repeat(250), "buttonLabel": "  " }),
    ])
    .unwrap();
    assert_eq!(
        (prompt.title.len(), prompt.button_label.as_str()),
        (PICKER_LABEL_MAX, "Allow access")
    );
    assert_eq!(
        finish_plugin_files_request(&store, "plexus", None),
        json!({ "ok": true, "folder": null })
    );
    assert_eq!(
        finish_plugin_files_request(&store, "plexus", Some(&sb.hermes))["error"],
        "protected"
    );
    assert_eq!(
        finish_plugin_files_request(&store, "plexus", Some(&sb.vault))["folder"]["id"],
        id
    );
    assert_eq!(
        try_handle(&store, "pluginFiles.grants", &[json!("plexus")])
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(try_handle(&store, "pluginFiles.unknown", &[]).is_none());

    // Swapping a granted folder for a symlink is caught as folder-changed.
    let swap = sb.root.join("swap");
    fs::create_dir(&swap).unwrap();
    let sg = add_grant(&store, "plexus", &swap, Read).unwrap();
    fs::remove_dir(&swap).unwrap();
    symlink(&sb.outside, &swap).unwrap();
    assert_eq!(
        ecode(&store, "plexus", &sg.id, O::List { path: "".into() }),
        "folder-changed"
    );
}

#[test]
fn plugin_files_verbatim_lock_access_and_revoke() {
    let strip = guards::strip_windows_verbatim_drive;
    assert_eq!(strip(r"\\?\C:\Vault\ok.txt"), Some(r"C:\Vault\ok.txt"));
    assert_eq!(strip(r"\\?\d:\"), Some(r"d:\"));
    let bad = r"\\?\UNC\s\x|\\.\C:\x|\\?\GLOBALROOT\x|\\?\C:/x|\\?\C:|\\?\1:\x|C:\x";
    assert!(bad.split('|').all(|p| strip(p).is_none()));
    let sb = Sandbox::new("fix");
    let (store, v) = (sb.store(), sb.vault.to_string_lossy());
    fs::create_dir_all(&sb.cfg).unwrap();
    let rows = json!({"version":1,"grants":{"p":[
        {"id":"0000000000000001","root":v},{"id":"0000000000000002","root":v,"access":"readonly"},
        {"id":"0000000000000003","root":v,"access":123},{"id":"0000000000000004","root":v,"access":null}
    ]}});
    fs::write(store.grants_path(), rows.to_string()).unwrap();
    let gs = list_grants(&store, "p").unwrap();
    let got: Vec<_> = gs.iter().map(|g| g.access).collect();
    assert_eq!(got, [ReadWrite, Read, Read, Read]);
    let ro = ecode(&store, "p", &gs[1].id, wt("x", "1", false));
    assert_eq!(ro, "read-only");
    let rev = |a| handle_plugin_files_revoke(&store, &[json!("p"), a]);
    for arg in [json!(123), json!(true), json!({})] {
        assert_eq!(rev(arg), json!({ "ok": true, "removed": 0 }));
    }
    assert_eq!(list_grants(&store, "p").unwrap().len(), 4);
    assert_eq!(rev(Value::Null), json!({ "ok": true, "removed": 4 }));
    std::thread::scope(|s| {
        for i in 0..8 {
            let (d, st) = (sb.root.join(format!("c{i}")), sb.store());
            fs::create_dir(&d).unwrap();
            s.spawn(move || add_grant(&st, "conc", &d, ReadWrite).unwrap());
        }
    });
    assert_eq!(list_grants(&sb.store(), "conc").unwrap().len(), 8);
}
