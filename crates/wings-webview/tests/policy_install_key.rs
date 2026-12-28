//! Preview origin host validation and install-key persistence.
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use wings_webview::policy::*;

fn file_url(p: &Path) -> String {
    url::Url::from_file_path(p).unwrap().to_string()
}

struct Fx {
    root: PathBuf,
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fx {
    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }
    fn write(&self, rel: &str) {
        let p = self.at(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "x").unwrap();
    }
    /// Desktop's default process state: a home that is not the fixture, the
    /// system temp folder, no registered Hermes home.
    fn ctx(&self) -> FileScopeContext {
        FileScopeContext {
            hermes_homes: vec![],
            home_dir: Some(self.at("not-home")),
            temp_dirs: vec![std::env::temp_dir()],
            cwd: self.root.clone(),
        }
    }
}

/// Desktop's `beforeAll` fixture.
fn fixture(name: &str) -> Fx {
    let base = std::env::temp_dir().join(format!("wings-file-scope-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();
    let fx = Fx {
        root: fs::canonicalize(&base).unwrap(),
    };
    for rel in [
        "A/index.html",
        "A/style.css",
        "A/sub/data.json",
        "A/.env",
        "B/canary.txt",
        "B/page.html",
    ] {
        fx.write(rel);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(fx.at("B/canary.txt"), fx.at("A/link.txt")).unwrap();
        fx.write("C/index.html");
        fx.write("C/config/local-secrets");
        symlink("config/local-secrets", fx.at("C/.env")).unwrap();
        symlink(".env", fx.at("A/settings.txt")).unwrap();
        symlink("sub", fx.at("A/.ssh")).unwrap();
    }
    fx
}

/// A gate whose committed document is `file`, served through `hermes-preview:`.
fn preview_gate(file: &Path, ctx: &FileScopeContext) -> (FileGate, String) {
    let mut gate = FileGate::default();
    let pin = file_pin_for(&file_url(file), ctx).expect("pin");
    let url = gate.preview_url(file, &pin).expect("scheme url");
    gate.did_navigate(&url, ctx);
    (gate, url)
}

/// The folder URL of a `hermes-preview:` document: origin, path secret and
/// the folder's absolute path, so `{base}/{rel}` names a file next to it.
fn origin_of(url: &str) -> String {
    url.rsplit_once('/').unwrap().0.to_string()
}

/// Review follow-up 4: an authority with a port or userinfo names no origin
/// (exact host match only), as round 2 refused.
#[cfg(unix)]
#[test]
fn preview_origin_refuses_port_and_userinfo_hosts() {
    let fx = fixture("authority");
    let ctx = fx.ctx();
    let (gate, url) = preview_gate(&fx.at("A/index.html"), &ctx);
    let t = preview_token(&url).unwrap().to_string();
    let rest = url
        .strip_prefix(&format!("hermes-preview://{t}"))
        .unwrap()
        .to_string();
    let rest_dir = origin_of(&rest);
    assert_eq!(
        preview_request_path(
            &format!("hermes-preview://{t}{rest_dir}/style.css"),
            false,
            &gate,
            &ctx
        )
        .as_deref(),
        Some(fx.at("A/style.css").as_path())
    );
    for authority in [
        format!("{t}:80"),
        format!("{t}:"),
        format!("x@{t}"),
        format!("x:y@{t}"),
        format!(":@{t}"),
        format!("@{t}"),
        format!("{t}@evil"),
        t.to_uppercase(),
    ] {
        let u = format!("hermes-preview://{authority}{rest}");
        assert_eq!(gate.origin_of_url(&u), None, "{u}");
        assert_eq!(gate.file_url_for(&u), None, "{u}");
        assert_eq!(
            preview_request_path(
                &format!("hermes-preview://{authority}{rest_dir}/style.css"),
                false,
                &gate,
                &ctx
            ),
            None,
            "{u}"
        );
        for from_host in [true, false] {
            assert_eq!(
                decide_navigation(
                    &NavRequest {
                        url: &u,
                        main_frame: true,
                        from_host,
                        download: false
                    },
                    &gate,
                    &ctx
                ),
                NavDecision::Block(NavBlock::FileNotAllowed),
                "{u}"
            );
        }
        assert_eq!(gate.display_url(&u), REDACTED_PREVIEW_URL, "{u}");
    }
    assert_eq!(preview_token(&format!("hermes-preview://{t}:80/x")), None);
    assert_eq!(preview_token(&format!("hermes-preview://x@{t}/x")), None);
}

#[cfg(unix)]
struct KeyDir {
    root: PathBuf,
    path: PathBuf,
}

#[cfg(unix)]
impl std::ops::Deref for KeyDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}

#[cfg(unix)]
impl AsRef<Path> for KeyDir {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

#[cfg(unix)]
impl Drop for KeyDir {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        if let Some(parent) = self.path.parent() {
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[cfg(unix)]
fn key_dir(name: &str) -> KeyDir {
    let d = std::env::temp_dir().join(format!("wings-install-key-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    let guard = KeyDir {
        path: d.join("cfg/hermes-wings/browser-origin.key"),
        root: d,
    };
    fs::create_dir_all(&guard.root).unwrap();
    guard
}

#[cfg(unix)]
fn counter_key(n: u8) -> [u8; 32] {
    [n; 32]
}

/// Review follow-up 3: a fresh key is 0600 in a 0700 folder and is reused; an
/// empty or wrong-length file is repaired atomically and then reused.
#[cfg(unix)]
#[test]
fn install_key_is_created_and_wrong_lengths_are_repaired() {
    use std::os::unix::fs::PermissionsExt;
    let path = key_dir("repair");
    let k = load_or_create_install_key(&path, &|| counter_key(1)).unwrap();
    assert_eq!(k, counter_key(1));
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        load_or_create_install_key(&path, &|| counter_key(2)).unwrap(),
        counter_key(1),
        "same key next run"
    );
    for (len, fresh) in [(0usize, 3u8), (31, 4), (33, 5), (4096, 6)] {
        fs::write(&path, vec![7u8; len]).unwrap();
        assert_eq!(
            load_or_create_install_key(&path, &|| counter_key(fresh)).unwrap(),
            counter_key(fresh),
            "len {len}"
        );
        assert_eq!(
            fs::read(&path).unwrap(),
            counter_key(fresh).to_vec(),
            "repaired on disk, len {len}"
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            load_or_create_install_key(&path, &|| counter_key(99)).unwrap(),
            counter_key(fresh),
            "stable after repair"
        );
    }
    // No temp files are left behind.
    let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// Review follow-up 3: a symlink, FIFO, device or folder at the key path is
/// never followed, read, blocked on or replaced.
#[cfg(unix)]
#[test]
fn install_key_refuses_symlinks_fifos_devices_and_folders() {
    use std::os::unix::fs::symlink;
    let path = key_dir("refuse");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let target = path.with_file_name("target.key");
    fs::write(&target, counter_key(8)).unwrap();
    // A symlink to a valid key: not followed.
    symlink(&target, &path).unwrap();
    assert_eq!(read_install_key_file(&path), InstallKeyFile::Refused);
    assert_eq!(load_or_create_install_key(&path, &|| counter_key(1)), None);
    assert!(
        fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink(),
        "never replaced"
    );
    fs::remove_file(&path).unwrap();
    // A dangling symlink: target never created.
    let missing = path.with_file_name("missing.key");
    symlink(&missing, &path).unwrap();
    assert_eq!(load_or_create_install_key(&path, &|| counter_key(1)), None);
    assert!(!missing.exists());
    fs::remove_file(&path).unwrap();
    // A symlink to /dev/zero: refused without reading.
    symlink("/dev/zero", &path).unwrap();
    assert_eq!(read_install_key_file(&path), InstallKeyFile::Refused);
    fs::remove_file(&path).unwrap();
    // A folder.
    fs::create_dir(&path).unwrap();
    assert_eq!(load_or_create_install_key(&path, &|| counter_key(1)), None);
    fs::remove_dir(&path).unwrap();
    // A FIFO: refused, and the read returns at once (a blocking open would hang here).
    let status = std::process::Command::new("mkfifo")
        .arg(path.as_os_str())
        .status()
        .unwrap();
    assert!(status.success());
    let (tx, rx) = std::sync::mpsc::channel();
    let p = path.to_path_buf();
    std::thread::spawn(move || {
        let _ = tx.send((
            read_install_key_file(&p),
            load_or_create_install_key(&p, &|| counter_key(1)),
        ));
    });
    let (read, key) = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("FIFO must not block");
    assert_eq!(read, InstallKeyFile::Refused);
    assert_eq!(key, None);
    fs::remove_file(&path).unwrap();
    // The open flags themselves refuse a symlink (ELOOP), so the check after
    // `symlink_metadata` is not the only barrier.
    symlink(&target, &path).unwrap();
    let opened = key_open_options().read(true).open(&path);
    assert!(opened.is_err(), "O_NOFOLLOW refuses a final symlink");
    assert_ne!(OPEN_NOFOLLOW_NONBLOCK, 0, "flags are known on this target");
    fs::remove_file(&path).unwrap();
}

/// Review follow-up 3: an unwritable folder falls back (no key) and writes nothing.
#[cfg(unix)]
#[test]
fn install_key_in_a_read_only_folder_falls_back() {
    use std::os::unix::fs::PermissionsExt;
    let path = key_dir("readonly");
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o500)).unwrap();
    // Root ignores the mode; the property only holds for a normal user.
    let writable = fs::write(dir.join("probe"), b"x").is_ok();
    if !writable {
        assert_eq!(load_or_create_install_key(&path, &|| counter_key(1)), None);
        assert!(!path.exists());
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
}

/// Review follow-up 3: 40 concurrent first runs agree on one key, which is the
/// key on disk; also when they all start from an empty (crashed) file.
#[cfg(unix)]
#[test]
fn install_key_concurrent_first_runs_agree() {
    for start_empty in [false, true] {
        for round in 0..5 {
            let path = key_dir(&format!("race-{start_empty}-{round}"));
            if start_empty {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, b"").unwrap();
            }
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(40));
            let handles: Vec<_> = (0..40u8)
                .map(|i| {
                    let (b, p) = (barrier.clone(), path.to_path_buf());
                    std::thread::spawn(move || {
                        b.wait();
                        load_or_create_install_key(&p, &|| counter_key(i + 1))
                    })
                })
                .collect();
            let keys: Vec<_> = handles
                .into_iter()
                .map(|h| h.join().unwrap().expect("a key"))
                .collect();
            assert!(
                keys.iter().all(|k| *k == keys[0]),
                "round {round} empty {start_empty}: {} distinct",
                {
                    let mut d = keys.clone();
                    d.sort();
                    d.dedup();
                    d.len()
                }
            );
            assert_eq!(fs::read(&path).unwrap(), keys[0].to_vec());
            // Without the lock, creation alone is still first-writer-wins.
            let path2 = key_dir(&format!("race-nolock-{start_empty}-{round}"));
            fs::create_dir_all(path2.parent().unwrap()).unwrap();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(40));
            let handles: Vec<_> = (0..40u8)
                .map(|i| {
                    let (b, p) = (barrier.clone(), path2.to_path_buf());
                    std::thread::spawn(move || {
                        b.wait();
                        install_key_once(&p, &|| counter_key(i + 1))
                    })
                })
                .collect();
            let keys: Vec<_> = handles
                .into_iter()
                .map(|h| h.join().unwrap().expect("a key"))
                .collect();
            assert!(
                keys.iter().all(|k| *k == keys[0]),
                "unlocked create round {round}"
            );
            assert_eq!(fs::read(&path2).unwrap(), keys[0].to_vec());
        }
    }
}
