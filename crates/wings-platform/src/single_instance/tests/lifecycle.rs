use super::{super::unix_accept::MAX_CONCURRENT_HANDOFFS, *};
use std::{
    io::Read,
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

/// The owner of a folder made here; the temporary folder itself can belong to root.
pub(super) fn my_uid() -> u32 {
    let dir = fresh_dir("u");
    std::fs::create_dir(&dir).unwrap();
    let uid = std::fs::metadata(&dir).unwrap().uid();
    std::fs::remove_dir(&dir).unwrap();
    uid
}

/// Repeatedly acquiring, serving, and dropping `Primary` joins the accept thread, closes the
/// listening socket fd, removes the socket path, and releases the lock immediately each time.
#[test]
fn single_instance_repeated_acquire_drop_joins_and_releases() {
    let dir = fresh_dir("rep");
    let sock = dir.join(SOCKET_FILE_NAME);
    let alias = dir.join("alias.sock");
    let lock = dir.join(LOCK_FILE_NAME);

    for i in 0..20usize {
        let (tx, rx) = handoff_channel();
        let held = primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap()).serve(tx);
        assert!(held.listening(), "iteration {i}");
        let _ = std::fs::remove_file(&alias);
        let linked = std::fs::hard_link(&sock, &alias).is_ok();

        let payload = Handoff {
            argv: vec![format!("iter-{i}")],
        };
        assert!(send(&dir, &payload).is_ok(), "iteration {i} handoff");
        assert_eq!(recv_timeout(&rx), Some(payload), "iteration {i} recv");

        let drop_start = Instant::now();
        drop(held);
        assert!(
            drop_start.elapsed() < Duration::from_millis(250),
            "iteration {i} drop took {:?}",
            drop_start.elapsed()
        );
        assert!(
            rx.is_closed(),
            "iteration {i}: accept thread must exit and drop tx before Drop returns"
        );
        assert!(
            std::fs::symlink_metadata(&sock).is_err(),
            "iteration {i}: socket path must be removed on Drop"
        );
        if linked {
            super::sweep::wait_socket_dead(&alias);
            let _ = std::fs::remove_file(&alias);
        }
    }

    let lock_file = open_lock_file(&lock, Some(effective_uid())).unwrap();
    assert!(
        lock_file.try_lock().is_ok(),
        "flock must be released immediately after final Drop"
    );
    drop(lock_file);
    let _ = std::fs::remove_dir_all(dir);
}

/// A stalled peer that stays connected for 500 ms without sending bytes must not block a
/// subsequent peer's handoff behind the 2 s connection deadline.
#[test]
fn single_instance_stalled_peer_does_not_block_second_handoff() {
    let dir = fresh_dir("hol");
    let (held, rx) = listen(primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap()));
    assert!(held.listening());

    let stalled = UnixStream::connect(dir.join(SOCKET_FILE_NAME)).unwrap();
    let staller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        drop(stalled);
    });
    // Give `accept_loop` a moment to accept the stalled peer into its active slot.
    std::thread::sleep(Duration::from_millis(50));

    let payload = Handoff {
        argv: vec!["wings".into(), "hermes://fast".into()],
    };
    let start = Instant::now();
    let outcome = acquire(&dir, &payload).unwrap();
    let received = recv_timeout(&rx);
    let elapsed = start.elapsed();

    assert!(
        matches!(outcome, Launch::Secondary { delivered: true }),
        "second peer must be delivered promptly (elapsed {elapsed:?})"
    );
    assert_eq!(received, Some(payload));
    assert!(
        elapsed < Duration::from_millis(250),
        "second peer blocked behind stalled peer (took {elapsed:?})"
    );

    staller.join().unwrap();
    drop(held);
    assert!(rx.is_closed());
    let _ = std::fs::remove_dir_all(dir);
}

/// Dropping `Primary` wakes and joins `accept_loop` promptly even when a peer is stalled or
/// when the socket path was removed externally before `Drop`.
#[test]
fn single_instance_drop_prompt_with_stalled_peer_or_missing_socket() {
    let dir = fresh_dir("dst");
    let (held, rx) = listen(primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap()));
    let mut stalled = UnixStream::connect(dir.join(SOCKET_FILE_NAME)).unwrap();
    stalled
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    std::thread::sleep(Duration::from_millis(30));

    let start = Instant::now();
    drop(held);
    assert!(
        start.elapsed() < Duration::from_millis(250),
        "drop waited behind stalled peer ({:?})",
        start.elapsed()
    );
    assert!(rx.is_closed());
    let mut buf = [0u8; 8];
    assert!(
        matches!(stalled.read(&mut buf), Ok(0)),
        "stalled peer must observe EOF once Primary drops"
    );
    let _ = std::fs::remove_dir_all(dir);

    let dir = fresh_dir("dmn");
    let (held, rx) = listen(primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap()));
    std::fs::remove_file(dir.join(SOCKET_FILE_NAME)).unwrap();
    let start = Instant::now();
    drop(held);
    assert!(
        start.elapsed() < Duration::from_millis(250),
        "drop stalled after socket path was unlinked ({:?})",
        start.elapsed()
    );
    assert!(rx.is_closed());
    let _ = std::fs::remove_dir_all(dir);
}

/// Filling all concurrent multiplexing slots with idle peers keeps the extra peer queued in
/// the kernel backlog until the 2 s deadlines expire, rather than starving or losing it.
#[test]
fn single_instance_full_concurrency_slots_still_deliver_after_timeout() {
    let dir = fresh_dir("cap");
    let (held, rx) = listen(primary(acquire(&dir, &Handoff { argv: vec![] }).unwrap()));
    let sock = dir.join(SOCKET_FILE_NAME);
    let _idle: Vec<UnixStream> = (0..MAX_CONCURRENT_HANDOFFS)
        .map(|_| UnixStream::connect(&sock).unwrap())
        .collect();
    std::thread::sleep(Duration::from_millis(50));

    let payload = Handoff {
        argv: vec!["after-cap".into()],
    };
    let start = Instant::now();
    assert!(
        matches!(
            acquire(&dir, &payload).unwrap(),
            Launch::Secondary { delivered: true }
        ),
        "peer past slot cap must succeed once idle slots expire ({:?})",
        start.elapsed()
    );
    assert_eq!(recv_timeout(&rx), Some(payload));
    drop(held);
    let _ = std::fs::remove_dir_all(dir);
}
