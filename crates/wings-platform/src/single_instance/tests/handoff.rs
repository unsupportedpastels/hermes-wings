use super::*;

/// Only Hermes Desktop's handoff field, exact JSON, within the size cap.
#[test]
fn single_instance_handoff_parse_is_strict() {
    assert_eq!(
        Handoff::parse(br#"{"argv":["a","hermes://x"]}"#),
        Some(Handoff {
            argv: vec!["a".into(), "hermes://x".into()],
        })
    );
    assert_eq!(
        relaunch_log_line(&Handoff {
            argv: vec!["hermes-wings".into()],
        }),
        "[second-instance] relaunch (deepLink=no)"
    );
    assert_eq!(
        relaunch_log_line(&Handoff {
            argv: vec!["hermes-wings".into(), "hermes://new".into()],
        }),
        "[second-instance] relaunch (deepLink=yes)"
    );
    for bad in [
        &br#"{"argv":["a"],"workingDirectory":"/"}"#[..],
        br#"{"argv":["a"],"argv":["b"]}"#,
        br#"{}"#,
        br#"{"argv":[1]}"#,
        br#"{"argv":"a"}"#,
        br#"{"argv":[]} {"argv":[]}"#,
        br#"["a"]"#,
        b"\xff\xfe",
    ] {
        assert_eq!(
            Handoff::parse(bad),
            None,
            "{}",
            String::from_utf8_lossy(bad)
        );
    }
    let big = Handoff {
        argv: vec!["x".repeat(MAX_HANDOFF_BYTES)],
    };
    let bytes = serde_json::to_vec(&big).unwrap();
    assert!(bytes.len() > MAX_HANDOFF_BYTES);
    assert_eq!(Handoff::parse(&bytes), None, "over the size cap");
    assert_eq!(
        big.encode(),
        br#"{"argv":[]}"#.to_vec(),
        "sender drops an oversize argv"
    );
}

/// Over the socket: a malformed or oversize message is dropped without an ack and never
/// reaches the app; the next valid handoff still does.
#[test]
fn single_instance_socket_drops_bad_messages() {
    use std::io::{Read, Write};
    let dir = fresh_dir("bad");
    let (tx, rx) = async_channel::unbounded();
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap()).serve(tx);
    for payload in [
        br#"{"argv":["a"],"extra":true}"#.to_vec(),
        vec![b' '; MAX_HANDOFF_BYTES + 512],
    ] {
        let mut s = std::os::unix::net::UnixStream::connect(dir.join(SOCKET_FILE_NAME)).unwrap();
        let _ = s.write_all(&payload);
        let _ = s.shutdown(std::net::Shutdown::Write);
        let mut ack = Vec::new();
        let _ = s.read_to_end(&mut ack);
        assert!(ack.is_empty(), "no ack for a rejected message");
    }
    assert!(
        send(
            &dir,
            &Handoff {
                argv: vec!["ok".into()],
            }
        )
        .is_ok()
    );
    assert_eq!(
        recv_timeout(&rx),
        Some(Handoff {
            argv: vec!["ok".into()],
        })
    );
    assert!(
        rx.try_recv().is_err(),
        "rejected messages never reached the app"
    );
    drop(held);
    let _ = std::fs::remove_dir_all(dir);
}

/// Short folders keep the socket in place; long ones get a hashed name in the per-user
/// runtime folder that fits `sun_path`.
#[test]
fn single_instance_socket_path_fits_sun_path() {
    let short = fresh_dir("sp");
    std::fs::create_dir_all(&short).unwrap();
    let place = first_place(&short, Some(Path::new("/run/user/1000")), 1000).unwrap();
    assert_eq!(
        place.path,
        std::fs::canonicalize(&short)
            .unwrap()
            .join(SOCKET_FILE_NAME)
    );
    assert_eq!(place.runtime, None);

    let long = long_dir("sp");
    let base = Path::new("/run/user/1000");
    let place = first_place(&long, Some(base), 1000).unwrap();
    let folder = base.join(RUNTIME_FOLDER_NAME);
    assert_eq!(place.runtime.as_deref(), Some(folder.as_path()));
    assert_eq!(place.path.parent(), Some(folder.as_path()));
    let name = place
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(name.len(), 16 + ".sock".len(), "{name}");
    assert!(place.path.as_os_str().len() <= SUN_PATH_MAX);
    assert_eq!(
        first_place(&long, Some(base), 1000).unwrap(),
        place,
        "stable"
    );
    let other = long_dir("sq");
    assert_ne!(
        first_place(&other, Some(base), 1000).unwrap().path,
        place.path
    );
    let tmp = first_place(&long, None, 1000).unwrap();
    assert_eq!(
        tmp.runtime.as_deref(),
        Some(Path::new("/tmp/hermes-wings-1000"))
    );
    let _ = std::fs::remove_dir_all(short);
    let _ = std::fs::remove_dir_all(long.parent().unwrap());
    let _ = std::fs::remove_dir_all(other.parent().unwrap());
}

/// A config folder with a path over 103 bytes still hands off: the socket lives `0600`
/// in a `0700` runtime folder, not in the config folder.
#[test]
fn single_instance_long_config_path_hands_off() {
    let _rt = lock_shared_runtime();
    let dir = long_dir("long");
    let (tx, rx) = async_channel::unbounded();
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap());
    assert!(held.listening(), "the long folder got a socket");
    let held = held.serve(tx);
    assert!(matches!(
        acquire(
            &dir,
            &Handoff {
                argv: vec!["long".into()],
            }
        )
        .unwrap(),
        Launch::Secondary { delivered: true }
    ));
    assert_eq!(
        recv_timeout(&rx),
        Some(Handoff {
            argv: vec!["long".into()],
        })
    );
    let place = socket_path(&dir, my_uid()).unwrap();
    assert!(!dir.join(SOCKET_FILE_NAME).exists());
    assert_eq!(mode(&place.path), 0o600);
    assert_eq!(mode(place.runtime.as_ref().unwrap()), 0o700);
    drop(held);
    assert!(!place.path.exists(), "the socket is removed on exit");
    let _ = std::fs::remove_dir_all(dir.parent().unwrap());
}

/// A runtime folder that is a symlink, owned by someone else, or open to group/other is
/// refused by both sides; a proper one is used (the control).
#[test]
fn single_instance_runtime_folder_refuses_unsafe() {
    let dir = long_dir("rt");
    let uid = my_uid();
    let handoff = Handoff { argv: vec![] };
    let base = fresh_dir("r");
    std::fs::create_dir_all(&base).unwrap();
    let folder = base.join("hw");
    let place = SocketPlace {
        path: folder.join("t.sock"),
        staging_prefix: ".si-t-".into(),
        runtime: Some(folder.clone()),
        uid,
    };
    // Control: missing folder is created 0700 and used.
    let (listener, _) = bind_at(&place).expect("a safe runtime folder is used");
    assert_eq!(mode(&folder), 0o700);
    drop(listener);
    std::fs::remove_dir_all(&folder).unwrap();

    // A symlink to a real 0700 folder (including trailing `/` and `/.` aliases).
    let real = base.join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(&real, &folder).unwrap();
    assert!(check_runtime_folder(&folder, uid, true).is_err());
    assert!(bind_at(&place).is_err(), "symlinked folder refused");
    assert!(send_to(&place, &handoff).is_err());
    let mut with_slash = folder.as_os_str().to_os_string();
    with_slash.push("/");
    for alias in [PathBuf::from(with_slash), folder.join(".")] {
        assert!(check_runtime_folder(&alias, uid, false).is_err());
        assert!(check_runtime_folder(&alias, uid, true).is_err());
        let alias_place = SocketPlace {
            runtime: Some(alias),
            ..place.clone()
        };
        assert!(bind_at(&alias_place).is_err());
        assert!(send_to(&alias_place, &handoff).is_err());
    }
    assert_eq!(
        std::fs::read_dir(&real).unwrap().count(),
        0,
        "nothing made through it"
    );
    std::fs::remove_file(&folder).unwrap();

    // A regular owner-only file at the folder name.
    std::fs::write(&folder, "").unwrap();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        check_runtime_folder(&folder, uid, false).is_err(),
        "the folder check itself refuses a non-directory"
    );
    assert!(bind_at(&place).is_err(), "a file is not a runtime folder");
    assert!(send_to(&place, &handoff).is_err());
    std::fs::remove_file(&folder).unwrap();

    // Group/other bits.
    std::fs::create_dir(&folder).unwrap();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(bind_at(&place).is_err(), "0755 folder refused");
    assert!(send_to(&place, &handoff).is_err());

    // Owned by another uid (as seen from that uid).
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    let foreign = SocketPlace {
        uid: uid + 1,
        ..place.clone()
    };
    assert!(bind_at(&foreign).is_err(), "foreign-owned folder refused");
    assert!(send_to(&foreign, &handoff).is_err());
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    let _ = std::fs::remove_dir_all(base);
    let _ = std::fs::remove_dir_all(dir.parent().unwrap());
}

/// A client that drips one byte at a time is cut at the 2 s total deadline, so a real
/// second launch still gets through.
#[test]
fn single_instance_slow_client_cannot_block_handoff() {
    use std::io::Write;
    let dir = fresh_dir("drip");
    let (tx, rx) = async_channel::unbounded();
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap()).serve(tx);
    let mut slow = std::os::unix::net::UnixStream::connect(dir.join(SOCKET_FILE_NAME)).unwrap();
    let dripper = std::thread::spawn(move || {
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(8) {
            if slow.write_all(b" ").is_err() {
                return Some(start.elapsed());
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        None
    });
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        send(
            &dir,
            &Handoff {
                argv: vec!["real".into()],
            }
        )
        .is_ok(),
        "the real second launch was delivered"
    );
    assert_eq!(
        recv_timeout(&rx),
        Some(Handoff {
            argv: vec!["real".into()],
        })
    );
    let cut = dripper
        .join()
        .unwrap()
        .expect("the slow client was cut off");
    assert!(cut < Duration::from_secs(4), "cut after {cut:?}");
    drop(held);
    let _ = std::fs::remove_dir_all(dir);
}

/// When the holder quits while the handoff is failing, the launch retries the lock once and
/// becomes the primary instead of exiting.
#[test]
fn single_instance_undelivered_retries_lock_once() {
    let dir = fresh_dir("retry");
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap()).without_listener();
    super::sweep::wait_socket_dead(&dir.join(SOCKET_FILE_NAME));
    let quitter = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        drop(held);
    });
    let launch = acquire(&dir, &Handoff { argv: vec![] }).unwrap();
    quitter.join().unwrap();
    let held = primary(launch);
    assert!(held.listening());
    drop(held);
    let _ = std::fs::remove_dir_all(dir);
}

/// Idle clients ahead of a real launch cannot stall it: connections are multiplexed
/// concurrently and each is cut at the receiver's 2 s deadline.
#[test]
fn single_instance_idle_connection_does_not_beat_handoff() {
    let dir = fresh_dir("idle");
    let (tx, rx) = async_channel::unbounded();
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap()).serve(tx);
    // Two idle connections stay open without blocking a real launch behind them.
    let idle_a = std::os::unix::net::UnixStream::connect(dir.join(SOCKET_FILE_NAME)).unwrap();
    let idle_b = std::os::unix::net::UnixStream::connect(dir.join(SOCKET_FILE_NAME)).unwrap();
    let start = std::time::Instant::now();
    assert!(
        matches!(
            acquire(
                &dir,
                &Handoff {
                    argv: vec!["real".into()],
                }
            )
            .unwrap(),
            Launch::Secondary { delivered: true }
        ),
        "the real launch was delivered after {:?}",
        start.elapsed()
    );
    assert!(
        start.elapsed() < Duration::from_millis(250),
        "real launch must not queue behind idle clients (took {:?})",
        start.elapsed()
    );
    assert_eq!(
        recv_timeout(&rx),
        Some(Handoff {
            argv: vec!["real".into()],
        })
    );
    drop((idle_a, idle_b, held));
    let _ = std::fs::remove_dir_all(dir);
}

/// The handoff queue is bounded: with 16 waiting, the next launch gets no ack and counts as
/// undelivered; once the app drains one, launches are delivered again.
#[test]
fn single_instance_full_queue_refuses_without_ack() {
    let dir = fresh_dir("full");
    let (tx, rx) = handoff_channel();
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap()).serve(tx);
    for i in 0..HANDOFF_QUEUE {
        assert!(
            send(
                &dir,
                &Handoff {
                    argv: vec![i.to_string()],
                }
            )
            .is_ok(),
            "handoff {i}"
        );
    }
    assert!(
        matches!(
            acquire(
                &dir,
                &Handoff {
                    argv: vec!["over".into()],
                }
            )
            .unwrap(),
            Launch::Secondary { delivered: false }
        ),
        "a full queue refuses the launch without an ack"
    );
    assert_eq!(rx.len(), HANDOFF_QUEUE, "nothing past the bound was queued");
    assert_eq!(
        rx.try_recv().ok(),
        Some(Handoff {
            argv: vec!["0".into()],
        })
    );
    assert!(
        send(
            &dir,
            &Handoff {
                argv: vec!["after".into()],
            }
        )
        .is_ok()
    );
    assert_eq!(rx.len(), HANDOFF_QUEUE);
    drop(held);
    let _ = std::fs::remove_dir_all(dir);
}

/// The sender connects only to a socket owned by the lock file's owner.
/// A foreign uid cannot be made in a test, so the expected owner is shifted through
/// `SocketPlace::uid` instead.
#[test]
fn single_instance_send_refuses_foreign_socket() {
    let dir = fresh_dir("own");
    let (tx, rx) = async_channel::unbounded();
    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap()).serve(tx);
    let mine = SocketPlace {
        path: dir.join(SOCKET_FILE_NAME),
        staging_prefix: ".si-".into(),
        runtime: None,
        uid: my_uid(),
    };
    let foreign = SocketPlace {
        uid: my_uid() + 1,
        ..mine.clone()
    };
    let err = send_to(
        &foreign,
        &Handoff {
            argv: vec!["x".into()],
        },
    )
    .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied, "{err}");
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        rx.try_recv().ok(),
        None,
        "nothing reached a socket of another owner"
    );
    assert!(
        send_to(
            &mine,
            &Handoff {
                argv: vec!["y".into()],
            }
        )
        .is_ok(),
        "control"
    );
    assert_eq!(
        recv_timeout(&rx),
        Some(Handoff {
            argv: vec!["y".into()],
        })
    );
    drop(held);
    let _ = std::fs::remove_dir_all(dir);
}

/// One config folder reached through a symlink and through its real path picks one socket:
/// the short link would fit in place, the long real path would not.
#[test]
fn single_instance_symlinked_config_folder_same_socket() {
    let _rt = lock_shared_runtime();
    let real = long_dir("cr");
    let link = fresh_dir("cl");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(link.join(SOCKET_FILE_NAME).as_os_str().len() <= SUN_PATH_MAX);
    let uid = my_uid();
    assert_eq!(
        first_place(&link, None, uid).unwrap(),
        first_place(&real, None, uid).unwrap()
    );
    let (tx, rx) = async_channel::unbounded();
    let held = primary(acquire(&real, &Handoff { argv: vec![] }).unwrap()).serve(tx);
    assert!(matches!(
        acquire(
            &link,
            &Handoff {
                argv: vec!["via link".into()],
            }
        )
        .unwrap(),
        Launch::Secondary { delivered: true }
    ));
    assert_eq!(
        recv_timeout(&rx),
        Some(Handoff {
            argv: vec!["via link".into()],
        })
    );
    drop(held);
    let _ = std::fs::remove_file(&link);
    let _ = std::fs::remove_dir_all(real.parent().unwrap());
}

/// macOS prefers launchd's per-user `$TMPDIR` over `/tmp`, with the same checks, and falls
/// back to `/tmp` when it fails them. Linux ignores `$TMPDIR`.
#[test]
fn single_instance_macos_prefers_per_user_tmpdir() {
    let fb = PathBuf::from("/tmp/hermes-wings-501");
    let mac = runtime_candidates(
        None,
        Some(Path::new("/var/folders/zz/abc/T/")),
        true,
        fb.clone(),
    );
    assert_eq!(
        mac,
        vec![
            Candidate {
                base: Some(PathBuf::from("/var/folders/zz/abc/T")),
                folder: PathBuf::from("/var/folders/zz/abc/T/hermes-wings"),
            },
            Candidate {
                base: None,
                folder: fb.clone(),
            },
        ]
    );
    let linux = runtime_candidates(
        None,
        Some(Path::new("/var/folders/zz/abc/T/")),
        false,
        fb.clone(),
    );
    assert_eq!(
        linux,
        vec![Candidate {
            base: None,
            folder: fb.clone(),
        }]
    );
    assert_eq!(
        runtime_candidates(None, Some(Path::new("rel/T")), true, fb.clone()).len(),
        1,
        "a relative TMPDIR is ignored"
    );

    let uid = my_uid();
    let root = fresh_dir("mt");
    let tmpdir = root.join("T");
    let fallback = root.join("fb");
    std::fs::create_dir_all(&tmpdir).unwrap();
    std::fs::set_permissions(&tmpdir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let pick = |create| {
        pick_place(
            places_for(
                runtime_candidates(None, Some(&tmpdir), true, fallback.clone()),
                uid,
            ),
            create,
        )
    };
    let place = pick(true).unwrap();
    assert_eq!(
        place.runtime.as_deref(),
        Some(fallback.as_path()),
        "0755 TMPDIR refused"
    );
    assert!(
        !tmpdir.join(RUNTIME_FOLDER_NAME).exists(),
        "nothing made in a refused TMPDIR"
    );
    std::fs::set_permissions(&tmpdir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let place = pick(true).unwrap();
    let folder = tmpdir.join(RUNTIME_FOLDER_NAME);
    assert_eq!(
        place.runtime.as_deref(),
        Some(folder.as_path()),
        "a private TMPDIR is preferred"
    );
    assert_eq!(mode(&folder), 0o700);
    assert_eq!(pick(false).unwrap(), place, "the sender agrees");
    let _ = std::fs::remove_dir_all(root);
}

/// A set but missing or unsafe `$XDG_RUNTIME_DIR` falls through to the next candidate
/// instead of leaving Wings with no socket.
#[test]
fn single_instance_unusable_xdg_falls_through() {
    let uid = my_uid();
    let root = fresh_dir("xd");
    std::fs::create_dir_all(&root).unwrap();
    let xdg = root.join("run");
    let fallback = root.join("fb");
    let pick = |create| {
        pick_place(
            places_for(
                runtime_candidates(Some(&xdg), None, false, fallback.clone()),
                uid,
            ),
            create,
        )
    };
    // Missing.
    assert_eq!(
        pick(true).unwrap().runtime.as_deref(),
        Some(fallback.as_path())
    );
    assert_eq!(
        pick(false).unwrap().runtime.as_deref(),
        Some(fallback.as_path()),
        "sender agrees"
    );
    // Open to group/other.
    std::fs::create_dir(&xdg).unwrap();
    std::fs::set_permissions(&xdg, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        pick(true).unwrap().runtime.as_deref(),
        Some(fallback.as_path())
    );
    assert!(!xdg.join(RUNTIME_FOLDER_NAME).exists());
    // A proper one is used (the control).
    std::fs::set_permissions(&xdg, std::fs::Permissions::from_mode(0o700)).unwrap();
    let folder = xdg.join(RUNTIME_FOLDER_NAME);
    assert_eq!(
        pick(true).unwrap().runtime.as_deref(),
        Some(folder.as_path())
    );
    assert_eq!(
        pick(false).unwrap().runtime.as_deref(),
        Some(folder.as_path())
    );
    let _ = std::fs::remove_dir_all(root);
}

/// The sender tries each usable place in order: a holder that bound in a later candidate
/// (an earlier launch saw another `$TMPDIR`/`$XDG_RUNTIME_DIR`) is still reached when an
/// earlier candidate is usable but has no socket.
#[test]
fn single_instance_sender_tries_each_candidate() {
    use std::io::{Read, Write};
    let uid = my_uid();
    let root = fresh_dir("tc");
    std::fs::create_dir_all(&root).unwrap();
    let xdg = root.join("run");
    std::fs::DirBuilder::new().mode(0o700).create(&xdg).unwrap();
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(xdg.join(RUNTIME_FOLDER_NAME))
        .unwrap();
    let fallback = root.join("fb");
    let places = places_for(
        runtime_candidates(Some(&xdg), None, false, fallback.clone()),
        uid,
    );
    let (listener, _) = bind_at(&places[1].0).unwrap();
    let usable = usable_places(places);
    assert_eq!(usable.len(), 2, "both candidates are usable");
    assert!(!usable[0].path.exists(), "the first one has no socket");
    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut bytes = Vec::new();
        conn.read_to_end(&mut bytes).unwrap();
        conn.write_all(b"ok").unwrap();
        bytes
    });
    let handoff = Handoff {
        argv: vec!["tmp".into()],
    };
    send_any(&usable, &handoff).expect("the holder in the later candidate is reached");
    assert_eq!(Handoff::parse(&server.join().unwrap()), Some(handoff));
    let _ = std::fs::remove_dir_all(root);
}

/// A primary that starts while the runtime folder lock is held cannot bind immediately, so
/// it retries in the background with exponential backoff (1 s, 2 s, ... capped at 30 s)
/// using the same safe bind path; once the lock is released, a later launch is delivered.
#[test]
fn single_instance_socketless_primary_binds_in_background() {
    let _rt = lock_shared_runtime();
    assert_eq!(
        next_retry_delay(Duration::from_secs(1)),
        Duration::from_secs(2)
    );
    assert_eq!(
        next_retry_delay(Duration::from_secs(2)),
        Duration::from_secs(4)
    );
    assert_eq!(
        next_retry_delay(Duration::from_secs(16)),
        Duration::from_secs(30)
    );
    assert_eq!(
        next_retry_delay(Duration::from_secs(30)),
        Duration::from_secs(30)
    );

    let uid = my_uid();
    let dir = long_dir("br");
    let place = pick_place(
        socket_places(&dir, &env_candidates(uid), uid).unwrap(),
        true,
    )
    .unwrap();
    let folder = place.runtime.clone().expect("long dir uses runtime folder");
    let folder_lock = lock_runtime_folder(&folder, uid).unwrap();

    let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap());
    assert!(
        !held.listening(),
        "initial bind failed while folder lock was held"
    );
    let (tx, rx) = handoff_channel();
    let held = held.serve(tx);

    // Free the folder lock before the first retry fires (1 s backoff).
    drop(folder_lock);
    let wait_deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !held.listening() && std::time::Instant::now() < wait_deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        held.listening(),
        "primary bound its socket on background retry"
    );
    let again = acquire(
        &dir,
        &Handoff {
            argv: vec!["after-retry".into()],
        },
    )
    .unwrap();
    assert!(
        matches!(again, Launch::Secondary { delivered: true }),
        "later launch was delivered after background bind"
    );
    assert_eq!(
        recv_timeout(&rx),
        Some(Handoff {
            argv: vec!["after-retry".into()],
        })
    );
    drop(held);
    assert!(
        rx.is_closed(),
        "accept thread joined on drop after retry bind"
    );
    assert!(
        !place.path.exists(),
        "socket removed on drop after retry bind"
    );
    let _ = std::fs::remove_dir_all(dir.parent().unwrap());
}
