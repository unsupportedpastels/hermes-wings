use super::*;

/// Wait briefly for any concurrent test's fork/exec child to close its inherited
/// `SOCK_CLOEXEC` copy of a dropped listener fd before expecting `connect(2)` to fail.
pub(super) fn wait_socket_dead(path: &Path) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match std::os::unix::net::UnixStream::connect(path) {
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
                    "expected socket {} to be dead (still accepting connections)",
                    path.display()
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
            Err(e) => panic!("expected socket {} to be dead, got: {e}", path.display()),
        }
    }
}

/// Wait briefly for any concurrent test's fork/exec child to close its inherited
/// `O_CLOEXEC` copy of a dropped lock fd before expecting `try_lock` to succeed.
fn wait_lock_released(path: &Path) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!(
                "expected lock {} to be released, got: {e:?}",
                path.display()
            ),
        }
    }
}

/// Stale staging folders from a crash are swept under the lock.
#[test]
fn single_instance_sweeps_stale_staging() {
    let dir = fresh_dir("sw");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir.join(".si-deadbeef"))
        .unwrap();
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap());
    assert!(!dir.join(".si-deadbeef").exists(), "stale staging removed");
    drop(held);
    let _ = std::fs::remove_dir_all(dir);
}

/// Dead hashed sockets in the runtime folder are swept under the lock: only `*.sock`
/// sockets of this user that refuse a connection; symlinks, live sockets, other files and
/// other names stay.
#[test]
fn single_instance_sweeps_dead_runtime_sockets() {
    let uid = my_uid();
    let folder = fresh_dir("ds");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&folder)
        .unwrap();
    let dead = |name: &str| {
        let path = folder.join(name);
        drop(UnixListener::bind(&path).unwrap());
        wait_socket_dead(&path);
    };
    dead("dead.sock");
    dead("target");
    dead("dead.other");
    let live = UnixListener::bind(folder.join("live.sock")).unwrap();
    std::os::unix::fs::symlink(folder.join("target"), folder.join("link.sock")).unwrap();
    std::fs::write(folder.join("file.sock"), "").unwrap();
    let place = SocketPlace {
        path: folder.join("t.sock"),
        staging_prefix: ".si-t-".into(),
        runtime: Some(folder.clone()),
        uid,
    };
    let (listener, _) = bind_at(&place).unwrap();
    let exists = |name: &str| std::fs::symlink_metadata(folder.join(name)).is_ok();
    assert!(!exists("dead.sock"), "a dead socket is swept");
    for keep in [
        "live.sock",
        "link.sock",
        "target",
        "file.sock",
        "dead.other",
        "t.sock",
    ] {
        assert!(exists(keep), "{keep} kept");
    }
    // Another user's dead socket (as seen from that uid) stays.
    dead("dead2.sock");
    sweep_dead_sockets(&folder, uid + 1);
    assert!(exists("dead2.sock"), "only sockets of this user are swept");
    sweep_dead_sockets(&folder, uid);
    assert!(!exists("dead2.sock"));
    drop((listener, live));
    let _ = std::fs::remove_dir_all(folder);
}

/// Tests never write to the real `/tmp`, `XDG_RUNTIME_DIR`, or `TMPDIR` runtime candidate:
/// under `cfg(test)`, `env_candidates` returns only the unique per-process scratch fallback
/// folder under `temp_dir`, and it fits `sun_path` even under a 66-byte `TMPDIR`.
#[test]
fn single_instance_tests_use_scratch_fallback() {
    let _rt = lock_shared_runtime();
    let uid = my_uid();
    let scratch = fallback_folder(uid);
    let expected = std::env::temp_dir().join(test_fallback_name(std::process::id()));
    assert_eq!(
        scratch, expected,
        "test fallback is unique per process under temp_dir"
    );
    assert_eq!(scratch, fallback_folder(uid), "stable within one process");
    let pid_name = test_fallback_name(std::process::id());
    assert!(
        pid_name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
        "case-insensitive-safe base-36 name: {pid_name}"
    );
    assert_ne!(
        test_fallback_name(std::process::id()),
        test_fallback_name(std::process::id().wrapping_add(1)),
        "distinct PIDs get distinct fallback folders"
    );
    let fake_tmp = PathBuf::from(format!("/{}", "t".repeat(65)));
    assert_eq!(fake_tmp.as_os_str().len(), 66);
    let sample_hash = "0123456789abcdef";
    for pid in [1u32, 3_410_418, 4_194_304, u32::MAX] {
        let folder = fake_tmp.join(test_fallback_name(pid));
        let path = folder.join(format!("{sample_hash}.sock"));
        let staging = folder
            .join(format!("{}xxxxxxxx", runtime_staging_prefix(sample_hash)))
            .join("s");
        assert!(
            path.as_os_str().len() <= SUN_PATH_MAX,
            "pid {pid} socket path too long: {} > {SUN_PATH_MAX}",
            path.as_os_str().len()
        );
        assert!(
            staging.as_os_str().len() <= SUN_PATH_MAX,
            "pid {pid} staging path too long: {} > {SUN_PATH_MAX}",
            staging.as_os_str().len()
        );
    }
    let candidates = env_candidates(uid);
    assert_eq!(
        candidates,
        vec![Candidate {
            base: None,
            folder: scratch.clone(),
        }],
        "real XDG_RUNTIME_DIR and TMPDIR candidates must be ignored under cfg(test)"
    );
    let dir = long_dir("tf");
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap());
    assert!(held.listening());
    let place = socket_path(&dir, uid).unwrap();
    assert_eq!(place.runtime.as_deref(), Some(scratch.as_path()));
    assert!(place.path.exists());
    drop(held);
    let _ = std::fs::remove_dir_all(dir.parent().unwrap());
}

/// `env_candidates_with` selects `XDG_RUNTIME_DIR` on Linux and `TMPDIR` on macOS through the
/// injected getter without reading the real process environment, ignoring relative values and
/// letting `socket_places` filter out candidates too long for `sun_path`.
#[test]
fn single_instance_env_candidates_with_selects_by_os() {
    let uid = my_uid();
    let fb = fallback_folder(uid);
    let xdg = PathBuf::from("/r/1");
    let tmp = PathBuf::from("/t/1");
    let get = |name: &str| match name {
        "XDG_RUNTIME_DIR" => Some(xdg.clone()),
        "TMPDIR" => Some(tmp.clone()),
        _ => None,
    };

    // Linux: uses XDG_RUNTIME_DIR, ignores TMPDIR.
    assert_eq!(
        env_candidates_with(uid, true, false, get),
        vec![
            Candidate {
                base: Some(xdg.clone()),
                folder: xdg.join(RUNTIME_FOLDER_NAME),
            },
            Candidate {
                base: None,
                folder: fb.clone(),
            },
        ]
    );
    // Linux with XDG unset: ignores TMPDIR, falls back.
    assert_eq!(
        env_candidates_with(uid, true, false, |n| (n == "TMPDIR").then(|| tmp.clone())),
        vec![Candidate {
            base: None,
            folder: fb.clone(),
        }]
    );
    // Linux with relative XDG: ignored.
    assert_eq!(
        env_candidates_with(uid, true, false, |n| {
            (n == "XDG_RUNTIME_DIR").then(|| PathBuf::from("rel/run"))
        }),
        vec![Candidate {
            base: None,
            folder: fb.clone(),
        }]
    );
    // Linux with XDG too long for sun_path: filtered out by socket_places, leaving fallback.
    let too_long_xdg = PathBuf::from(format!("/{}", "x".repeat(90)));
    let dir = long_dir("ev");
    let cands = env_candidates_with(uid, true, false, |n| {
        (n == "XDG_RUNTIME_DIR").then(|| too_long_xdg.clone())
    });
    assert_eq!(cands.len(), 2);
    let places = socket_places(&dir, &cands, uid).unwrap();
    assert_eq!(places.len(), 1, "too-long XDG candidate filtered out");
    assert_eq!(places[0].0.runtime.as_deref(), Some(fb.as_path()));
    let _ = std::fs::remove_dir_all(dir.parent().unwrap());

    // macOS: uses TMPDIR, ignores XDG_RUNTIME_DIR.
    assert_eq!(
        env_candidates_with(uid, false, true, get),
        vec![
            Candidate {
                base: Some(tmp.clone()),
                folder: tmp.join(RUNTIME_FOLDER_NAME),
            },
            Candidate {
                base: None,
                folder: fb.clone(),
            },
        ]
    );
    // macOS with TMPDIR unset (even if XDG is set): falls back.
    assert_eq!(
        env_candidates_with(uid, false, true, |n| {
            (n == "XDG_RUNTIME_DIR").then(|| xdg.clone())
        }),
        vec![Candidate {
            base: None,
            folder: fb.clone(),
        }]
    );
    // macOS with both unset: falls back.
    assert_eq!(
        env_candidates_with(uid, false, true, |_| None),
        vec![Candidate {
            base: None,
            folder: fb.clone(),
        }]
    );
    // Other Unix (neither Linux nor macOS): ignores both, falls back.
    assert_eq!(
        env_candidates_with(uid, false, false, get),
        vec![Candidate {
            base: None,
            folder: fb,
        }]
    );
}

/// Two instances on different long config folders share the runtime folder. One sweeps a
/// dead socket while the other renames its fresh socket onto that very name, interleaved
/// between the sweep's inode re-check and its unlink: the folder-wide lock keeps the live
/// socket.
#[test]
fn single_instance_folder_lock_keeps_fresh_socket() {
    let _rt = lock_shared_runtime();
    let uid = my_uid();
    let dir_a = long_dir("fla");
    let dir_b = long_dir("flb");
    // A crashed run of B left a dead socket at B's name.
    let place_b = pick_place(
        socket_places(&dir_b, &env_candidates(uid), uid).unwrap(),
        true,
    )
    .unwrap();
    assert!(place_b.runtime.is_some());
    drop(UnixListener::bind(&place_b.path).unwrap());
    wait_socket_dead(&place_b.path);
    let (b_tx, b_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let b_dir = dir_b.clone();
    let hook: Box<dyn FnOnce() + Send> = Box::new(move || {
        // B starts while A sits between the re-check and the unlink.
        std::thread::spawn(move || {
            let b = acquire(&b_dir, &Handoff { argv: vec![] });
            let _ = done_tx.send(());
            let _ = b_tx.send(b);
        });
        let _ = done_rx.recv_timeout(Duration::from_secs(1));
    });
    *SWEEP_UNLINK_HOOK.lock().unwrap() = Some((place_b.path.clone(), hook));
    let a = primary(acquire(&dir_a, &Handoff { argv: vec![] }).unwrap());
    assert!(
        SWEEP_UNLINK_HOOK.lock().unwrap().is_none(),
        "the sweep reached the seam"
    );
    let b = primary(b_rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap());
    assert!(a.listening() && b.listening());
    assert!(
        std::fs::symlink_metadata(&place_b.path).is_ok_and(|m| m.file_type().is_socket()),
        "B's live socket survived A's sweep"
    );
    let (tx, rx) = handoff_channel();
    let b = b.serve(tx);
    send(
        &dir_b,
        &Handoff {
            argv: vec!["b".into()],
        },
    )
    .unwrap();
    assert_eq!(
        recv_timeout(&rx),
        Some(Handoff {
            argv: vec!["b".into()],
        })
    );
    let lock = place_b.runtime.as_ref().unwrap().join(FOLDER_LOCK_NAME);
    assert_eq!(mode(&lock), 0o600);
    assert!(
        std::fs::symlink_metadata(&lock)
            .unwrap()
            .file_type()
            .is_file()
    );
    drop((a, b));
    let _ = std::fs::remove_dir_all(dir_a.parent().unwrap());
    let _ = std::fs::remove_dir_all(dir_b.parent().unwrap());
}

/// Fill the accept backlog of `path` on a background thread so `connect(2)` blocks.
fn spawn_backlog_filler(path: PathBuf) -> std::sync::mpsc::Receiver<()> {
    let (fill_tx, fill_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(s) = std::os::unix::net::UnixStream::connect(&path) {
            drop(s);
            if fill_tx.send(()).is_err() {
                break;
            }
        }
    });
    fill_rx
}

/// A holder that never accepts and whose backlog is full blocks `connect(2)`. The sweep
/// gives it a short timeout, counts it as alive and keeps its socket, and startup finishes
/// promptly.
#[test]
fn single_instance_sweep_skips_wedged_holder() {
    let _rt = lock_shared_runtime();
    let uid = my_uid();
    let folder = fresh_dir("wg");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&folder)
        .unwrap();
    let wedged_path = folder.join("wedged.sock");
    let wedged = UnixListener::bind(&wedged_path).unwrap();
    let fill_rx = spawn_backlog_filler(wedged_path.clone());
    let mut queued = 0;
    while fill_rx.recv_timeout(Duration::from_millis(500)).is_ok() {
        queued += 1;
    }
    assert!(queued > 0, "the backlog took connections");
    let place = SocketPlace {
        path: folder.join("t.sock"),
        staging_prefix: ".si-t-".into(),
        runtime: Some(folder.clone()),
        uid,
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let started = std::time::Instant::now();
    std::thread::spawn(move || {
        let _ = tx.send(bind_at(&place).map(|(listener, _)| listener));
    });
    let bound = rx.recv_timeout(Duration::from_secs(3));
    let elapsed = started.elapsed();
    let kept = std::fs::symlink_metadata(&wedged_path).is_ok();
    drop(wedged);
    let listener = bound.expect("startup blocked on a wedged holder").unwrap();
    assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
    assert!(
        kept,
        "a socket that does not answer in time counts as alive"
    );
    drop(listener);
    let _ = std::fs::remove_dir_all(folder);
}

/// Twenty wedged sockets must not hold the folder lock for 20 * 200 ms = 4 s or spawn
/// unbounded probe threads: the sweep stops probing at `SWEEP_TOTAL_BUDGET` (1 s), keeps
/// every unprobed socket, and parks at most `MAX_SWEEP_PROBE_THREADS` threads across
/// repeated sweeps.
#[test]
fn single_instance_sweep_caps_budget_and_threads() {
    let _rt = lock_shared_runtime();
    let wait_zero = std::time::Instant::now() + Duration::from_secs(2);
    while active_probe_threads() > 0 && std::time::Instant::now() < wait_zero {
        std::thread::sleep(Duration::from_millis(20));
    }
    let uid = my_uid();
    let folder = fresh_dir("wb");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&folder)
        .unwrap();

    let mut listeners = Vec::new();
    let mut paths = Vec::new();
    let mut fillers = Vec::new();
    for i in 0..20 {
        let p = folder.join(format!("w{i:02}.sock"));
        let l = UnixListener::bind(&p).unwrap();
        fillers.push(spawn_backlog_filler(p.clone()));
        paths.push(p);
        listeners.push(l);
    }
    for (i, rx) in fillers.into_iter().enumerate() {
        let mut queued = 0;
        while rx.recv_timeout(Duration::from_millis(400)).is_ok() {
            queued += 1;
        }
        assert!(
            queued > 0,
            "wedged socket {i} accepted at least one queued connection"
        );
    }

    let place = SocketPlace {
        path: folder.join("t.sock"),
        staging_prefix: ".si-t-".into(),
        runtime: Some(folder.clone()),
        uid,
    };
    let started = std::time::Instant::now();
    let (listener, _) = bind_at(&place).unwrap();
    let elapsed = started.elapsed();
    let active_after_first = active_probe_threads();
    assert!(
        elapsed < SWEEP_TOTAL_BUDGET + Duration::from_millis(400),
        "sweep took {elapsed:?} (budget {SWEEP_TOTAL_BUDGET:?})"
    );
    assert!(
        active_after_first <= MAX_SWEEP_PROBE_THREADS,
        "parked probe threads after first sweep: {active_after_first} > {MAX_SWEEP_PROBE_THREADS}"
    );
    for p in &paths {
        assert!(
            std::fs::symlink_metadata(p).is_ok(),
            "kept wedged socket {}",
            p.display()
        );
    }

    // Two more sweeps while all 20 sockets remain wedged must still respect the thread cap.
    sweep_dead_sockets(&folder, uid);
    let active_after_second = active_probe_threads();
    assert!(
        active_after_second <= MAX_SWEEP_PROBE_THREADS,
        "parked probe threads after second sweep: {active_after_second} > {MAX_SWEEP_PROBE_THREADS}"
    );
    let third_started = std::time::Instant::now();
    sweep_dead_sockets(&folder, uid);
    let third_elapsed = third_started.elapsed();
    let active_after_third = active_probe_threads();
    assert!(
        active_after_third <= MAX_SWEEP_PROBE_THREADS,
        "parked probe threads after third sweep: {active_after_third} > {MAX_SWEEP_PROBE_THREADS}"
    );
    assert!(
        third_elapsed < Duration::from_secs(1),
        "third sweep took {third_elapsed:?}"
    );
    for p in &paths {
        assert!(
            std::fs::symlink_metadata(p).is_ok(),
            "kept wedged socket {}",
            p.display()
        );
    }

    drop(listener);
    drop(listeners);
    let wait_done = std::time::Instant::now() + Duration::from_secs(2);
    while active_probe_threads() > 0 && std::time::Instant::now() < wait_done {
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = std::fs::remove_dir_all(folder);
}

struct ForceRefusedGuard;
impl Drop for ForceRefusedGuard {
    fn drop(&mut self) {
        *FORCE_REFUSED_PATH.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// `ECONNREFUSED` alone is never proof of death: when the owner still holds the companion
/// `<name>.sock.lock` flock, the sweep keeps the socket even if `connect(2)` returns
/// `ConnectionRefused` (matching macOS XNU's full-backlog behavior). Once the owner crashes
/// (releasing the lock and closing the listener), the sweep removes both the socket and its
/// companion lock; legacy dead sockets without a companion lock and orphaned lock files are
/// also swept.
#[test]
fn single_instance_sweep_keeps_refused_socket_with_live_companion_lock() {
    let _rt = lock_shared_runtime();
    let uid = my_uid();
    let folder = fresh_dir("cl");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&folder)
        .unwrap();
    let place = SocketPlace {
        path: folder.join("owner.sock"),
        staging_prefix: ".si-o-".into(),
        runtime: Some(folder.clone()),
        uid,
    };
    let (listener, bound) = bind_at(&place).unwrap();
    let sock_path = bound.path.clone();
    let lock_path = companion_lock_path(&sock_path);
    assert_eq!(mode(&lock_path), 0o600, "companion lock is owner-only");

    // 1. Live owner holding companion lock, with connect forced to report ConnectionRefused.
    *FORCE_REFUSED_PATH.lock().unwrap() = Some(sock_path.clone());
    let _guard = ForceRefusedGuard;
    sweep_dead_sockets(&folder, uid);
    assert!(
        std::fs::symlink_metadata(&sock_path).is_ok(),
        "live socket with held companion lock must survive ECONNREFUSED"
    );
    assert!(
        std::fs::symlink_metadata(&lock_path).is_ok(),
        "held companion lock must stay"
    );
    drop(_guard);

    // 2. Crashed owner (listener and companion lock dropped without Primary::drop):
    //    both the dead socket and its matching companion lock are swept.
    drop(listener);
    drop(bound);
    wait_socket_dead(&sock_path);
    wait_lock_released(&lock_path);
    sweep_dead_sockets(&folder, uid);
    assert!(
        std::fs::symlink_metadata(&sock_path).is_err(),
        "dead socket with released matching companion lock is swept"
    );
    assert!(
        std::fs::symlink_metadata(&lock_path).is_err(),
        "matching companion lock is swept with its dead socket"
    );

    // 3. Truly dead legacy socket with no companion lock is still swept.
    let legacy_dead = folder.join("legacy.sock");
    drop(UnixListener::bind(&legacy_dead).unwrap());
    wait_socket_dead(&legacy_dead);
    sweep_dead_sockets(&folder, uid);
    assert!(
        std::fs::symlink_metadata(&legacy_dead).is_err(),
        "dead legacy socket with no companion lock is swept"
    );

    // 4. Planted symlink at companion lock path is never followed and keeps the socket.
    let sym_sock = folder.join("sym.sock");
    drop(UnixListener::bind(&sym_sock).unwrap());
    let victim = folder.join("victim.txt");
    std::fs::write(&victim, "keep").unwrap();
    let sym_lock = companion_lock_path(&sym_sock);
    std::os::unix::fs::symlink(&victim, &sym_lock).unwrap();
    sweep_dead_sockets(&folder, uid);
    assert!(
        std::fs::symlink_metadata(&sym_sock).is_ok(),
        "socket with non-regular companion lock is kept"
    );
    assert!(
        std::fs::symlink_metadata(&sym_lock).is_ok_and(|m| m.file_type().is_symlink()),
        "symlink companion lock is left untouched"
    );
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");

    // 5. Orphaned companion lock (no matching socket) is swept.
    let orphan_lock = folder.join("orphan.sock.lock");
    std::fs::write(&orphan_lock, "0 0\n").unwrap();
    std::fs::set_permissions(&orphan_lock, std::fs::Permissions::from_mode(0o600)).unwrap();
    sweep_dead_sockets(&folder, uid);
    assert!(
        std::fs::symlink_metadata(&orphan_lock).is_err(),
        "orphaned companion lock is swept"
    );

    // 6. Stale/mismatched companion lock does not cause a live replacement socket to be swept.
    let mm_place = SocketPlace {
        path: folder.join("mismatch.sock"),
        staging_prefix: ".si-m-".into(),
        runtime: Some(folder.clone()),
        uid,
    };
    let (old_l, old_b) = bind_at(&mm_place).unwrap();
    drop(old_l);
    drop(old_b);
    std::fs::remove_file(&mm_place.path).unwrap();
    let replacement = UnixListener::bind(&mm_place.path).unwrap();
    sweep_dead_sockets(&folder, uid);
    assert!(
        std::fs::symlink_metadata(&mm_place.path).is_ok(),
        "live replacement socket survives stale mismatched companion lock"
    );
    drop(replacement);

    // 7. Clean shutdown via Primary::drop removes both runtime socket and companion lock.
    let dir = long_dir("clc");
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap());
    let rt_place = socket_path(&dir, uid).unwrap();
    let rt_lock = companion_lock_path(&rt_place.path);
    assert!(rt_place.path.exists() && rt_lock.exists());
    drop(held);
    assert!(!rt_place.path.exists(), "runtime socket removed on drop");
    assert!(!rt_lock.exists(), "companion lock removed on drop");

    let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    let _ = std::fs::remove_dir_all(folder);
}

#[cfg(target_os = "macos")]
#[test]
fn single_instance_macos_pcblist_detects_direct_and_renamed_sockets() {
    let folder = fresh_dir("mp");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&folder)
        .unwrap();

    // Direct bind with full backlog (connect returns ECONNREFUSED on XNU).
    let wedged_path = folder.join("wedged.sock");
    let wedged = UnixListener::bind(&wedged_path).unwrap();
    let fill_rx = spawn_backlog_filler(wedged_path.clone());
    let mut queued = 0;
    while fill_rx.recv_timeout(Duration::from_millis(400)).is_ok() {
        queued += 1;
    }
    assert!(queued > 0);
    let paths = mac_bound_stream_paths().expect("pcblist snapshot succeeds");
    assert!(
        mac_path_is_live(&paths, &folder, &wedged_path),
        "live direct socket is listed in pcblist"
    );

    // Renamed socket bound in a legacy staging dir (`.si-<stem>-<id>/s`).
    let stem = "0123456789abcdef";
    let staging = folder.join(format!(".si-{stem}-deadbeef"));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&staging)
        .unwrap();
    let final_path = folder.join(format!("{stem}.sock"));
    let renamed = UnixListener::bind(staging.join("s")).unwrap();
    std::fs::rename(staging.join("s"), &final_path).unwrap();
    let paths = mac_bound_stream_paths().expect("pcblist snapshot succeeds");
    assert!(
        mac_path_is_live(&paths, &folder, &final_path),
        "live renamed legacy socket is detected via staging path in pcblist"
    );

    // Closed socket is absent from pcblist.
    drop(wedged);
    drop(renamed);
    let paths = mac_bound_stream_paths().expect("pcblist snapshot succeeds");
    assert!(
        !mac_path_is_live(&paths, &folder, &wedged_path),
        "closed direct socket is not listed in pcblist"
    );
    assert!(
        !mac_path_is_live(&paths, &folder, &final_path),
        "closed renamed socket is not listed in pcblist"
    );

    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn single_instance_sweep_refuses_symlink_aliases_open_dir_and_empty_prefix() {
    let uid = my_uid();
    let root = fresh_dir("sa");
    let real = root.join("rt");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&real)
        .unwrap();
    let exists = |p: &Path| std::fs::symlink_metadata(p).is_ok();
    let dead = real.join("d.sock");
    drop(UnixListener::bind(&dead).unwrap());
    wait_socket_dead(&dead);
    let orphan = real.join("o.sock.lock");
    let hidden = real.join(".sock.lock");
    for p in [&orphan, &hidden] {
        std::fs::write(p, "0 0\n").unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let link = root.join("ln");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let mut link_slash = link.as_os_str().to_os_string();
    link_slash.push("/");
    for alias in [link.clone(), PathBuf::from(link_slash), link.join(".")] {
        sweep_dead_sockets(&alias, uid);
        assert!(exists(&dead) && exists(&orphan), "kept via {alias:?}");
    }
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();
    sweep_dead_sockets(&real, uid);
    assert!(exists(&dead) && exists(&orphan), "0755 dir refused");
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();

    // Real 0700 folder with trailing `/` and `/.` still sweeps; hidden `.sock.lock` stays.
    let mut real_slash = real.as_os_str().to_os_string();
    real_slash.push("/");
    sweep_dead_sockets(Path::new(&real_slash), uid);
    assert!(!exists(&dead) && !exists(&orphan) && exists(&hidden));
    let dead2 = real.join("e.sock");
    drop(UnixListener::bind(&dead2).unwrap());
    wait_socket_dead(&dead2);
    sweep_dead_sockets(&real.join("."), uid);
    assert!(!exists(&dead2) && exists(&hidden));

    // Empty staging prefix must not sweep arbitrary subdirectories.
    let keep_dir = real.join("keep");
    std::fs::create_dir(&keep_dir).unwrap();
    std::fs::write(keep_dir.join("s"), b"x").unwrap();
    super::super::unix_sweep::sweep_staging(&real, "");
    assert!(exists(&keep_dir.join("s")));

    #[cfg(target_os = "linux")]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let raw_dir = root.join(OsStr::from_bytes(b"r_\xff"));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&raw_dir)
            .unwrap();
        let raw_orphan = raw_dir.join("x.sock.lock");
        std::fs::write(&raw_orphan, "0 0\n").unwrap();
        std::fs::set_permissions(&raw_orphan, std::fs::Permissions::from_mode(0o600)).unwrap();
        sweep_dead_sockets(&raw_dir, uid);
        assert!(!exists(&raw_orphan), "non-UTF-8 orphan lock swept");
    }
    let _ = std::fs::remove_dir_all(root);
}
