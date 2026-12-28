mod handoff;
mod lifecycle;
mod sweep;

use super::*;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::time::Duration;

const CHILD_DIR: &str = "WINGS_SINGLE_INSTANCE_CHILD_DIR";

/// Serializes tests that share the per-process fallback runtime directory or
/// process-global test hooks (`SWEEP_UNLINK_HOOK`, `FORCE_REFUSED_PATH`, `ACTIVE_PROBE_THREADS`).
fn lock_shared_runtime() -> std::sync::MutexGuard<'static, ()> {
    static GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
    GUARD.lock().unwrap_or_else(|e| e.into_inner())
}

fn fresh_dir(tag: &str) -> PathBuf {
    // Short names: the in-place socket path must fit the 103-byte sun_path bound.
    let id = uuid::Uuid::new_v4().simple().to_string();
    let dir = std::env::temp_dir().join(format!("s{tag}{}", &id[..6]));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777
}

fn primary(launch: Launch) -> Primary {
    match launch {
        Launch::Primary(p) => p,
        Launch::Secondary { .. } => panic!("expected to hold the lock"),
    }
}

fn recv_timeout(rx: &async_channel::Receiver<Handoff>) -> Option<Handoff> {
    for _ in 0..1_500 {
        if let Ok(h) = rx.try_recv() {
            return Some(h);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

/// A config folder whose socket path cannot fit `sun_path` in place (over 103 bytes).
fn long_dir(tag: &str) -> PathBuf {
    let dir = fresh_dir(tag).join("x".repeat(80));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    assert!(dir.join(SOCKET_FILE_NAME).as_os_str().len() > SUN_PATH_MAX);
    dir
}

fn my_uid() -> u32 {
    std::fs::metadata(std::env::temp_dir()).unwrap().uid()
}

/// Test-local helper: first place for `runtime_base` and `/tmp/hermes-wings-<uid>`,
/// unchecked (never touches `/tmp`).
fn first_place(dir: &Path, runtime_base: Option<&Path>, uid: u32) -> std::io::Result<SocketPlace> {
    let fallback = PathBuf::from(format!("/tmp/{RUNTIME_FOLDER_NAME}-{uid}"));
    let candidates = runtime_candidates(runtime_base, None, false, fallback);
    Ok(socket_places(dir, &candidates, uid)?.swap_remove(0).0)
}

/// Places for hand-built candidates (paths under the test `TMPDIR` can be too deep to fit
/// `sun_path` through `socket_places`; the choice logic is the same).
fn places_for(candidates: Vec<Candidate>, uid: u32) -> Vec<(SocketPlace, Option<PathBuf>)> {
    candidates
        .into_iter()
        .map(|c| {
            let place = SocketPlace {
                path: c.folder.join("t.sock"),
                staging_prefix: ".si-t-".into(),
                runtime: Some(c.folder),
                uid,
            };
            (place, c.base)
        })
        .collect()
}

/// A second launch on the same config folder hands its argv to the running instance and the
/// process exits 0, never reaching the app.
#[test]
fn single_instance_second_launch_hands_off_and_exits() {
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        let handoff = Handoff {
            argv: vec!["hermes-wings".into(), "hermes://open".into()],
        };
        // A secondary exits 0 inside `startup`; returning at all means it would start the app.
        let _held = startup(Path::new(&dir), &handoff);
        panic!("second launch did not exit");
    }
    let dir = fresh_dir("exit");
    let (tx, rx) = async_channel::unbounded();
    let guard = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap()).serve(tx);
    assert!(guard.listening());
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "single_instance::tests::single_instance_second_launch_hands_off_and_exits",
            "--exact",
            "--test-threads=1",
        ])
        .env(CHILD_DIR, &dir)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(0), "second launch exits 0: {status}");
    assert_eq!(
        recv_timeout(&rx),
        Some(Handoff {
            argv: vec!["hermes-wings".into(), "hermes://open".into()],
        }),
        "the running instance received the second launch's argv"
    );
    drop(guard);
    let _ = std::fs::remove_dir_all(dir);
}

/// The lock is per config folder: QA runs with their own folder stay independent, while a
/// second claim on the same folder becomes a secondary.
#[test]
fn single_instance_different_config_folders_run_together() {
    let a = fresh_dir("a");
    let b = fresh_dir("b");
    let first = primary(acquire(&a, &Handoff { argv: vec![] }).unwrap());
    let second = primary(acquire(&b, &Handoff { argv: vec![] }).unwrap());
    assert!(first.listening() && second.listening());
    let (tx, rx) = async_channel::unbounded();
    let first = first.serve(tx);
    let again = acquire(
        &a,
        &Handoff {
            argv: vec!["x".into()],
        },
    )
    .unwrap();
    assert!(
        matches!(again, Launch::Secondary { delivered: true }),
        "the same folder stays single-instance"
    );
    assert_eq!(
        recv_timeout(&rx),
        Some(Handoff {
            argv: vec!["x".into()]
        })
    );
    drop((first, second));
    let _ = std::fs::remove_dir_all(a);
    let _ = std::fs::remove_dir_all(b);
}

/// After a crash the OS has released the lock but the socket file is left behind: the next
/// launch becomes the primary and replaces it. A symlink at the socket name is replaced as a
/// name, never followed.
#[test]
fn single_instance_stale_socket_is_replaced_after_crash() {
    let dir = fresh_dir("stale");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    // The crashed run's leftovers: an unlocked lock file and a dead socket.
    std::fs::write(dir.join(LOCK_FILE_NAME), "").unwrap();
    let sock = dir.join(SOCKET_FILE_NAME);
    drop(UnixListener::bind(&sock).unwrap());
    // Wait briefly for any concurrent test's fork/exec child to close its
    // inherited SOCK_CLOEXEC copy of the listener fd before asserting it is dead.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match std::os::unix::net::UnixStream::connect(&sock) {
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                ) =>
            {
                break;
            }
            Ok(stream) => {
                drop(stream);
                assert!(
                    std::time::Instant::now() < deadline,
                    "the leftover socket is dead (still accepting connections after 2s)"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("expected leftover socket to be dead, got: {e}"),
        }
    }
    let (tx, rx) = async_channel::unbounded();
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap());
    assert!(held.listening(), "the stale socket was replaced");
    let held = held.serve(tx);
    assert!(matches!(
        acquire(
            &dir,
            &Handoff {
                argv: vec!["again".into()]
            }
        )
        .unwrap(),
        Launch::Secondary { delivered: true }
    ));
    assert_eq!(
        recv_timeout(&rx),
        Some(Handoff {
            argv: vec!["again".into()]
        })
    );
    drop(held);
    let _ = std::fs::remove_dir_all(dir);

    // A symlink planted at the socket name: replaced, its target untouched.
    // Use a separate directory so a concurrent test's fork/exec cannot hold the
    // just-dropped flock open across the non-sleeping symlink-skip path.
    let dir = fresh_dir("st2");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, "keep").unwrap();
    std::os::unix::fs::symlink(&victim, dir.join(SOCKET_FILE_NAME)).unwrap();
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap());
    assert!(held.listening());
    let meta = std::fs::symlink_metadata(dir.join(SOCKET_FILE_NAME)).unwrap();
    assert!(
        meta.file_type().is_socket(),
        "the symlink name now holds the socket"
    );
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    drop(held);
    let _ = std::fs::remove_dir_all(dir);
}

/// The lock file is never opened through a symlink, dangling or not.
#[test]
fn single_instance_lock_never_follows_symlink() {
    let dir = fresh_dir("lnk");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    let missing = dir.join("planted-target");
    std::os::unix::fs::symlink(&missing, dir.join(LOCK_FILE_NAME)).unwrap();
    assert!(acquire(&dir, &Handoff { argv: vec![] }).is_err());
    assert!(
        !missing.exists(),
        "a dangling symlink target is never created"
    );
    std::fs::remove_file(dir.join(LOCK_FILE_NAME)).unwrap();
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, "keep").unwrap();
    std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::os::unix::fs::symlink(&victim, dir.join(LOCK_FILE_NAME)).unwrap();
    assert!(acquire(&dir, &Handoff { argv: vec![] }).is_err());
    assert_eq!(mode(&victim), 0o644, "the symlink target is never narrowed");
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    let _ = std::fs::remove_dir_all(dir);
}

/// A second launch never connects through a symlink at the socket name.
#[test]
fn single_instance_send_refuses_symlinked_socket() {
    let dir = fresh_dir("sock");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    let real = dir.join("other.sock");
    let listener = UnixListener::bind(&real).unwrap();
    listener.set_nonblocking(true).unwrap();
    std::os::unix::fs::symlink(&real, dir.join(SOCKET_FILE_NAME)).unwrap();
    assert!(send(&dir, &Handoff { argv: vec![] }).is_err());
    assert!(
        listener.accept().is_err(),
        "nothing connected through the symlink"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// Lock and socket are 0600 from creation even under umask 002 (run in a child process,
/// since a wrapper with umask 077 would hide a missing mode).
#[test]
fn single_instance_files_owner_only_under_umask_002() {
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        let dir = PathBuf::from(dir);
        let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap());
        assert!(held.listening());
        std::fs::write(dir.join("control"), "").unwrap();
        // Keep the socket on disk for the parent to inspect.
        std::mem::forget(held);
        return;
    }
    let root = fresh_dir("m");
    std::fs::create_dir_all(&root).unwrap();
    // A folder the child creates (kept short for the socket path limit).
    let dir = root.join("p");
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg("umask 002 && exec \"$0\" \"$@\"")
        .arg(std::env::current_exe().unwrap())
        .args([
            "single_instance::tests::single_instance_files_owner_only_under_umask_002",
            "--exact",
            "--test-threads=1",
        ])
        .env(CHILD_DIR, &dir)
        .status()
        .unwrap();
    assert!(status.success(), "child run failed: {status}");
    assert_eq!(
        mode(&dir.join("control")),
        0o664,
        "the child ran under umask 002"
    );
    assert_eq!(
        mode(&dir.join(LOCK_FILE_NAME)),
        0o600,
        "lock file is owner-only"
    );
    let sock = dir.join(SOCKET_FILE_NAME);
    assert!(
        std::fs::symlink_metadata(&sock)
            .unwrap()
            .file_type()
            .is_socket()
    );
    assert_eq!(mode(&sock), 0o600, "socket is owner-only");
    assert_eq!(mode(&dir), 0o700, "a folder Wings creates is owner-only");
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".si-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "staging folder removed: {leftovers:?}"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// A second launch whose handoff gets no answer still exits 0, and says so in `desktop.log`.
#[test]
fn single_instance_undelivered_handoff_is_logged() {
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        let _held = startup(Path::new(&dir), &Handoff { argv: vec![] });
        panic!("second launch did not exit");
    }
    let dir = fresh_dir("log");
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap()).without_listener();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "single_instance::tests::single_instance_undelivered_handoff_is_logged",
            "--exact",
            "--test-threads=1",
        ])
        .env(CHILD_DIR, &dir)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(0), "second launch exits 0: {status}");
    let log = std::fs::read_to_string(crate::app_log::log_path_in(&dir)).unwrap_or_default();
    assert!(log.contains(UNDELIVERED_LOG_LINE), "desktop.log: {log:?}");
    drop(held);
    let _ = std::fs::remove_dir_all(dir);
}

/// The lock is held for the whole run even when there is no listener and the receive loop
/// ends at once: a second launch stays a secondary.
#[test]
fn single_instance_lock_outlives_receive_loop() {
    let dir = fresh_dir("hold");
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap()).without_listener();
    let (_guard, rx) = listen(held);
    assert!(rx.is_closed(), "sender dropped when there is no listener");
    drop(rx);
    assert!(
        matches!(
            acquire(&dir, &Handoff { argv: vec![] }).unwrap(),
            Launch::Secondary { delivered: false }
        ),
        "the lock outlived the ended receive loop"
    );
    drop(_guard);
    let _ = std::fs::remove_dir_all(dir);
}

/// If a lock file is unlinked and replaced between `open` and `flock`, both
/// `lock_runtime_folder` and `acquire` detect the inode mismatch via `fstat` vs `lstat`,
/// drop the stale fd, and retry so the returned lock matches the current path inode.
#[test]
fn single_instance_lock_rechecks_inode_after_flock() {
    let uid = my_uid();
    let folder = fresh_dir("li");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&folder)
        .unwrap();
    let folder_lock_path = folder.join(FOLDER_LOCK_NAME);
    std::fs::write(&folder_lock_path, "").unwrap();
    let old_folder_ino = std::fs::symlink_metadata(&folder_lock_path).unwrap().ino();
    let replace_path = folder_lock_path.clone();
    *LOCK_BEFORE_FLOCK_HOOK.lock().unwrap() = Some((
        folder_lock_path.clone(),
        Box::new(move || {
            std::fs::remove_file(&replace_path).unwrap();
            std::fs::write(&replace_path, "new").unwrap();
            std::fs::set_permissions(&replace_path, std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }),
    ));
    let held_folder = lock_runtime_folder(&folder, uid).unwrap();
    assert!(
        LOCK_BEFORE_FLOCK_HOOK.lock().unwrap().is_none(),
        "folder lock hook ran"
    );
    let current_folder_ino = std::fs::symlink_metadata(&folder_lock_path).unwrap().ino();
    assert_eq!(
        held_folder.metadata().unwrap().ino(),
        current_folder_ino,
        "folder lock holds the current inode, not the unlinked one ({old_folder_ino})"
    );
    drop(held_folder);
    let _ = std::fs::remove_dir_all(&folder);

    let dir = fresh_dir("ai");
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let lock_path = dir.join(LOCK_FILE_NAME);
    std::fs::write(&lock_path, "").unwrap();
    let replace_lock = lock_path.clone();
    *LOCK_BEFORE_FLOCK_HOOK.lock().unwrap() = Some((
        lock_path.clone(),
        Box::new(move || {
            std::fs::remove_file(&replace_lock).unwrap();
            std::fs::write(&replace_lock, "new").unwrap();
            std::fs::set_permissions(&replace_lock, std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }),
    ));
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap());
    assert!(
        LOCK_BEFORE_FLOCK_HOOK.lock().unwrap().is_none(),
        "acquire lock hook ran"
    );
    let current_lock_ino = std::fs::symlink_metadata(&lock_path).unwrap().ino();
    assert_eq!(
        held.lock_inode(),
        current_lock_ino,
        "acquire holds the current lock inode"
    );
    drop(held);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `open_lock_file` checks ownership BEFORE calling `fchmod`, so a planted foreign-owned
/// hard link's permissions are never altered.
#[test]
fn single_instance_open_lock_checks_owner_before_chmod() {
    let uid = my_uid();
    let folder = fresh_dir("oc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&folder)
        .unwrap();
    let lock_path = folder.join(FOLDER_LOCK_NAME);
    std::fs::write(&lock_path, "keep").unwrap();
    std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o644)).unwrap();

    let err = open_lock_file(&lock_path, Some(uid + 1)).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied, "{err}");
    assert_eq!(
        mode(&lock_path),
        0o644,
        "foreign lock file mode must not be narrowed"
    );

    let err = lock_runtime_folder(&folder, uid + 1).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied, "{err}");
    assert_eq!(
        mode(&lock_path),
        0o644,
        "lock_runtime_folder must not narrow foreign lock"
    );

    // Control: matching owner succeeds and narrows mode to 0600.
    let file = open_lock_file(&lock_path, Some(uid)).unwrap();
    assert_eq!(mode(&lock_path), 0o600);
    drop(file);
    let _ = std::fs::remove_dir_all(folder);
}

/// `acquire` verifies ownership against the process's effective uid (`geteuid()`), never
/// trusting `metadata(dir).uid()`: a foreign-owned folder or lock file is refused before
/// any `fchmod`, and `open_lock_file` removes any file created by `create_new` whose owner
/// does not match `expected_uid` so no stray lock file is left behind.
#[test]
fn single_instance_acquire_uses_effective_uid() {
    let uid = effective_uid();
    assert_eq!(uid, my_uid(), "effective_uid() matches the process uid");

    // Existing 0644 lock file in a folder owned by another uid (simulated via expected_uid).
    let dir = fresh_dir("eu");
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let lock_path = dir.join(LOCK_FILE_NAME);
    std::fs::write(&lock_path, "keep").unwrap();
    std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o644)).unwrap();

    let err = match acquire_with_uid(&dir, &Handoff { argv: vec![] }, uid + 1) {
        Err(e) => e,
        Ok(_) => panic!("acquire must refuse a folder/lock owned by another uid"),
    };
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied, "{err}");
    assert_eq!(
        mode(&lock_path),
        0o644,
        "foreign lock file mode must not be narrowed"
    );

    // Missing lock file in a folder owned by another uid: refused, no stray lock created.
    std::fs::remove_file(&lock_path).unwrap();
    let err = match acquire_with_uid(&dir, &Handoff { argv: vec![] }, uid + 1) {
        Err(e) => e,
        Ok(_) => panic!("acquire must refuse a foreign-owned folder with no lock file"),
    };
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied, "{err}");
    assert!(
        !lock_path.exists(),
        "no stray lock file left in foreign folder"
    );

    // Direct open_lock_file create_new with mismatched expected_uid unlinks what it created.
    let stray = dir.join("stray.lock");
    let err = open_lock_file(&stray, Some(uid + 1)).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied, "{err}");
    assert!(
        !stray.exists(),
        "open_lock_file must not leave a stray file after create_new"
    );

    // Control: matching effective uid succeeds and narrows an existing 0644 lock file to 0600.
    std::fs::write(&lock_path, "ok").unwrap();
    std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let held = primary(acquire_with_uid(&dir, &Handoff { argv: vec![] }, uid).unwrap());
    assert_eq!(mode(&lock_path), 0o600);
    drop(held);
    let _ = std::fs::remove_dir_all(dir);
}

/// `Drop` removes the in-place `wings-instance.sock` cleanly (leaving `wings-instance.lock`
/// intact), startup recovers from both a stale dead socket and a leftover 0-byte file after
/// acquiring the lock, and `remove_stale_socket` refuses symlinks, regular files, and
/// foreign-owned sockets.
#[test]
fn single_instance_drop_cleans_socket_and_startup_recovers_stale_socket_file() {
    let uid = my_uid();

    // 1. Clean shutdown via `Drop` removes the in-place socket.
    let dir = fresh_dir("drp");
    let sock = dir.join(SOCKET_FILE_NAME);
    let lock = dir.join(LOCK_FILE_NAME);
    let (tx, rx) = handoff_channel();
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap()).serve(tx);
    assert!(held.listening());
    assert!(std::fs::symlink_metadata(&sock).is_ok_and(|m| m.file_type().is_socket()));
    drop(held);
    drop(rx);
    assert!(
        std::fs::symlink_metadata(&sock).is_err(),
        "Drop must remove in-place wings-instance.sock"
    );
    assert!(
        std::fs::symlink_metadata(&lock).is_ok_and(|m| m.file_type().is_file()),
        "flock lock file stays on disk across clean exit"
    );

    // 2. Restart after a simulated stale dead socket (e.g. SIGKILL / direct exit).
    drop(UnixListener::bind(&sock).unwrap());
    let stale_ino = std::fs::symlink_metadata(&sock).unwrap().ino();
    // Pin the stale inode so ext4/tmpfs cannot recycle it before rebind.
    std::fs::hard_link(&sock, dir.join("stale.pin")).unwrap();
    let (tx, rx) = handoff_channel();
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap()).serve(tx);
    assert!(held.listening());
    let new_ino = std::fs::symlink_metadata(&sock).unwrap().ino();
    assert_ne!(new_ino, stale_ino, "stale socket must be replaced");
    assert_eq!(mode(&sock), 0o600);
    assert!(matches!(
        acquire(
            &dir,
            &Handoff {
                argv: vec!["restarted".into()]
            }
        )
        .unwrap(),
        Launch::Secondary { delivered: true }
    ));
    assert_eq!(
        recv_timeout(&rx),
        Some(Handoff {
            argv: vec!["restarted".into()]
        })
    );
    drop(held);
    drop(rx);
    assert!(std::fs::symlink_metadata(&sock).is_err());
    let _ = std::fs::remove_dir_all(&dir);

    // 3. Restart after a leftover 0-byte regular file at `wings-instance.sock`.
    let dir = fresh_dir("zbf");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    let sock = dir.join(SOCKET_FILE_NAME);
    std::fs::write(dir.join(LOCK_FILE_NAME), "").unwrap();
    std::fs::write(&sock, "").unwrap();
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap());
    assert!(held.listening());
    assert!(std::fs::symlink_metadata(&sock).is_ok_and(|m| m.file_type().is_socket()));
    assert_eq!(mode(&sock), 0o600);
    drop(held);
    assert!(std::fs::symlink_metadata(&sock).is_err());
    let _ = std::fs::remove_dir_all(&dir);

    // 4. `remove_stale_socket` refuses symlinks (live or dangling), regular files,
    //    foreign-owned sockets, and missing paths, while unlinking owned sockets.
    let dir = fresh_dir("rss");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    let missing = dir.join("missing.sock");
    assert!(!super::unix_lock::remove_stale_socket(&missing, uid));

    let victim = dir.join("victim.txt");
    std::fs::write(&victim, "keep").unwrap();
    let live_link = dir.join("live-link.sock");
    std::os::unix::fs::symlink(&victim, &live_link).unwrap();
    assert!(!super::unix_lock::remove_stale_socket(&live_link, uid));
    assert!(std::fs::symlink_metadata(&live_link).is_ok_and(|m| m.file_type().is_symlink()));
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");

    let dangling_link = dir.join("dangling-link.sock");
    std::os::unix::fs::symlink(&missing, &dangling_link).unwrap();
    assert!(!super::unix_lock::remove_stale_socket(&dangling_link, uid));
    assert!(std::fs::symlink_metadata(&dangling_link).is_ok_and(|m| m.file_type().is_symlink()));

    assert!(!super::unix_lock::remove_stale_socket(&victim, uid));
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");

    let dead = dir.join("dead.sock");
    drop(UnixListener::bind(&dead).unwrap());
    assert!(!super::unix_lock::remove_stale_socket(&dead, uid + 1));
    assert!(std::fs::symlink_metadata(&dead).is_ok_and(|m| m.file_type().is_socket()));
    assert!(super::unix_lock::remove_stale_socket(&dead, uid));
    assert!(std::fs::symlink_metadata(&dead).is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn open_lock_file_uses_nofollow_nonblock_retries_unlink_and_sets_cloexec() {
    let _guard = lock_shared_runtime();
    let dir = fresh_dir("nofol");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    let uid = effective_uid();

    // Existing FIFO is refused without blocking.
    let fifo = dir.join("fifo.lock");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(status.success(), "mkfifo failed: {status}");
    assert_eq!(
        open_lock_file(&fifo, Some(uid)).unwrap_err().kind(),
        std::io::ErrorKind::InvalidInput
    );

    // Symlink swapped in between `symlink_metadata` and `open` is rejected by `O_NOFOLLOW`.
    let lock = dir.join("race.lock");
    let victim = dir.join("victim.txt");
    std::fs::write(&lock, "").unwrap();
    std::fs::write(&victim, "keep").unwrap();
    std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o644)).unwrap();
    let swap_lock = lock.clone();
    let swap_victim = victim.clone();
    *LOCK_BEFORE_OPEN_HOOK.lock().unwrap() = Some((
        lock.clone(),
        Box::new(move || {
            std::fs::remove_file(&swap_lock).unwrap();
            std::os::unix::fs::symlink(&swap_victim, &swap_lock).unwrap();
        }),
    ));
    let err = open_lock_file(&lock, Some(uid)).unwrap_err();
    assert!(LOCK_BEFORE_OPEN_HOOK.lock().unwrap().is_none());
    if crate::app_log::OPEN_NOFOLLOW_NONBLOCK != 0 {
        use std::os::unix::fs::OpenOptionsExt;
        let expected_eloop = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(crate::app_log::OPEN_NOFOLLOW_NONBLOCK)
            .open(&lock)
            .unwrap_err()
            .raw_os_error();
        assert!(expected_eloop.is_some());
        assert_eq!(err.raw_os_error(), expected_eloop);
    }
    assert_eq!(mode(&victim), 0o644);
    std::fs::remove_file(&lock).unwrap();

    // File unlinked between `create_new` (`AlreadyExists`) and `open` retries cleanly.
    std::fs::write(&lock, "").unwrap();
    let unlink_lock = lock.clone();
    *LOCK_BEFORE_OPEN_HOOK.lock().unwrap() = Some((
        lock.clone(),
        Box::new(move || {
            std::fs::remove_file(&unlink_lock).unwrap();
        }),
    ));
    let recreated = open_lock_file(&lock, Some(uid)).unwrap();
    assert!(LOCK_BEFORE_OPEN_HOOK.lock().unwrap().is_none());
    assert_eq!(mode(&lock), 0o600);
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        const O_CLOEXEC: u32 = 0o2_000_000;
        let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", recreated.as_raw_fd()))
            .expect("read fdinfo");
        let flags = info
            .lines()
            .find_map(|line| line.strip_prefix("flags:"))
            .and_then(|rest| u32::from_str_radix(rest.trim(), 8).ok())
            .expect("parse fdinfo flags");
        assert_ne!(flags & O_CLOEXEC, 0, "lock fd must have O_CLOEXEC");
    }
    drop(recreated);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn single_instance_tightens_owned_writable_config_dir() {
    use std::{fs, io::ErrorKind::PermissionDenied};
    let (uid, empty, dir) = (effective_uid(), Handoff { argv: vec![] }, fresh_dir("tw"));
    let chmod = |m| fs::set_permissions(&dir, fs::Permissions::from_mode(m)).unwrap();
    let denied = |r: std::io::Result<Launch>| assert_eq!(r.err().unwrap().kind(), PermissionDenied);
    fs::create_dir(&dir).unwrap();
    chmod(0o775);
    let (tx, rx) = handoff_channel();
    let held = startup(&dir, &empty).unwrap().serve(tx);
    assert_eq!(mode(&dir), 0o700);
    let sec = acquire(&dir, &empty).unwrap();
    assert!(matches!(sec, Launch::Secondary { delivered: true }));
    assert_eq!(recv_timeout(&rx).as_ref(), Some(&empty));
    drop((held, rx));
    for m in [0o777, 0o720, 0o702, 0o755] {
        chmod(m);
        drop(primary(acquire(&dir, &empty).unwrap()));
        assert_eq!(mode(&dir), if m == 0o755 { 0o755 } else { 0o700 }, "{m:#o}");
    }
    chmod(0o775);
    denied(acquire_with_uid(&dir, &empty, uid.wrapping_add(1)));
    assert_eq!(mode(&dir), 0o775);
    let link = fresh_dir("twl");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    denied(acquire(&link, &empty));
    assert_eq!(mode(&dir), 0o775);
    let _ = (fs::remove_file(link), fs::remove_dir_all(dir));
}
