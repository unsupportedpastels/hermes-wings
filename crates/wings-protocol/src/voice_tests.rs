use super::*;
use crate::credentials::{
    NativeTokenSet, StoredRecord, clear_runtime_record, deny_os_keychain, sync_runtime_record,
};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, mpsc};

fn drain_request(s: &mut TcpStream) {
    let mut r = BufReader::new(s.try_clone().unwrap());
    let (mut ln, mut cl) = (String::new(), 0usize);
    while r.read_line(&mut ln).unwrap_or(0) > 2 {
        let raw = ln.as_bytes();
        if raw.len() > 15 && raw[..15].eq_ignore_ascii_case(b"content-length:") {
            cl = ln[15..].trim().parse().unwrap_or(0);
        }
        ln.clear();
    }
    let mut body = vec![0u8; cl];
    let _ = r.read_exact(&mut body);
}

const CANCEL_BOUND: Duration = Duration::from_millis(250);
const CLOSE_BOUND: Duration = Duration::from_millis(500);
const LARGE_WAV_BYTES: usize = 12 * 1024 * 1024;
const LARGE_RCVBUF_BYTES: u32 = 32 * 1024;
const DRAIN_RELEASE_DELAY: Duration = Duration::from_millis(50);

fn bind_clamped_listener(rcvbuf: u32) -> TcpListener {
    let rt = Builder::new_current_thread().enable_io().build().unwrap();
    let _guard = rt.enter();
    let sock = tokio::net::TcpSocket::new_v4().unwrap();
    // Clamp SO_RCVBUF before listen() (below Windows' 64 KiB default) so accepted
    // sockets inherit a small window and disable OS loopback autotuning without unsafe.
    sock.set_recv_buffer_size(rcvbuf).unwrap();
    sock.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let l = sock.listen(16).unwrap().into_std().unwrap();
    l.set_nonblocking(false).unwrap();
    l
}

fn wait_peer_closed_counting(s: &mut TcpStream) -> (bool, usize, Instant) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0usize;
    loop {
        match s.read(&mut buf) {
            Ok(0) => return (true, total, Instant::now()),
            Ok(n) => total = total.saturating_add(n),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::BrokenPipe) => {
                return (true, total, Instant::now());
            }
            Err(_) => return (false, total, Instant::now()),
        }
    }
}

fn wait_peer_closed(s: &mut TcpStream) -> (bool, Instant) {
    let (closed, _, at) = wait_peer_closed_counting(s);
    (closed, at)
}

fn assert_aborts_stalled(
    send_partial: bool,
    run: impl FnOnce(&Connection, &AtomicBool) -> Res<()>,
) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let conn = Connection {
        url: format!("http://{}", l.local_addr().unwrap()),
        ..Default::default()
    };
    let (acc_tx, acc_rx) = mpsc::channel();
    let srv = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        if send_partial {
            let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
            drain_request(&mut s);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1024\r\n\r\n{");
            let _ = s.flush();
        }
        let _ = acc_tx.send(());
        wait_peer_closed(&mut s)
    });
    let flag = Arc::new(AtomicBool::new(false));
    let trigger_flag = Arc::clone(&flag);
    let (cancel_tx, cancel_rx) = mpsc::channel();
    let trigger = std::thread::spawn(move || {
        acc_rx.recv_timeout(Duration::from_secs(15)).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let canceled_at = Instant::now();
        trigger_flag.store(true, Ordering::Release);
        let _ = cancel_tx.send(canceled_at);
    });
    let res = run(&conn, &flag);
    let returned_at = Instant::now();
    trigger.join().unwrap();
    let canceled_at = cancel_rx.recv().unwrap();
    let (closed, closed_at) = srv.join().unwrap();
    let return_elapsed = returned_at.saturating_duration_since(canceled_at);
    let close_elapsed = closed_at.saturating_duration_since(canceled_at);
    eprintln!(
        "assert_aborts_stalled(partial={send_partial}): return={return_elapsed:?} close={close_elapsed:?}"
    );
    assert_eq!(res, Err(CANCELED));
    assert!(
        return_elapsed <= CANCEL_BOUND,
        "returned in {return_elapsed:?} after cancel"
    );
    assert!(closed, "peer TCP socket stayed open after cancel");
    assert!(
        close_elapsed <= CLOSE_BOUND,
        "peer socket closed in {close_elapsed:?} after cancel"
    );
}

#[test]
fn pre_canceled_skips_dialing() {
    deny_os_keychain();
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    silent.set_nonblocking(true).unwrap();
    let conn = Connection {
        url: format!("http://{}", silent.local_addr().unwrap()),
        ..Default::default()
    };
    let cancel = AtomicBool::new(true);
    assert_eq!(
        transcribe_wav_with_cancel(&conn, b"RIFF", None, &cancel),
        Err(CANCELED)
    );
    assert_eq!(
        check_voice_ready_for_profile_with_cancel(&conn, None, &cancel),
        Err(CANCELED)
    );
    assert!(matches!(
        silent.accept(),
        Err(e) if e.kind() == ErrorKind::WouldBlock
    ));
}

#[test]
fn cancel_aborts_stalled_transcribe_and_ready_requests() {
    deny_os_keychain();
    assert_aborts_stalled(false, |c, f| {
        transcribe_wav_with_cancel(c, b"RIFF", None, f).map(|_| ())
    });
    assert_aborts_stalled(false, |c, f| {
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async { transcribe_wav_with_cancel(c, b"RIFF", None, f).map(|_| ()) })
    });
    assert_aborts_stalled(true, |c, f| {
        transcribe_wav_with_cancel(c, b"RIFF", None, f).map(|_| ())
    });
    assert_aborts_stalled(false, |c, f| {
        check_voice_ready_for_profile_with_cancel(c, None, f).map(|_| ())
    });
}

#[test]
fn cancel_aborts_stalled_oauth_refresh_without_retry() {
    deny_os_keychain();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    sync_runtime_record(
        &base,
        &StoredRecord {
            oauth: Some(NativeTokenSet {
                access_token: "cancel-old-tok".into(),
                refresh_token: "cancel-rt-1".into(),
                expires_at: 2_500_000_000,
                provider: "nous".into(),
                user_id: "u1".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    let (acc_tx, acc_rx) = mpsc::channel();
    let srv = std::thread::spawn(move || {
        let (mut first, _) = l.accept().unwrap();
        drain_request(&mut first);
        let reply =
            b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
        let _ = first.write_all(reply);
        drop(first);
        let (mut refresh, _) = l.accept().unwrap();
        let _ = acc_tx.send(());
        let (closed, closed_at) = wait_peer_closed(&mut refresh);
        l.set_nonblocking(true).unwrap();
        let retried = !matches!(l.accept(), Err(e) if e.kind() == ErrorKind::WouldBlock);
        (closed, closed_at, retried)
    });
    let flag = Arc::new(AtomicBool::new(false));
    let trigger_flag = Arc::clone(&flag);
    let (cancel_tx, cancel_rx) = mpsc::channel();
    let trigger = std::thread::spawn(move || {
        acc_rx.recv_timeout(Duration::from_secs(15)).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let canceled_at = Instant::now();
        trigger_flag.store(true, Ordering::Release);
        let _ = cancel_tx.send(canceled_at);
    });
    let conn = Connection {
        url: base.clone(),
        token: "cancel-old-tok".into(),
        oauth: true,
        ..Default::default()
    };
    let res = transcribe_wav_with_cancel(&conn, b"RIFF", None, &flag);
    let returned_at = Instant::now();
    trigger.join().unwrap();
    let canceled_at = cancel_rx.recv().unwrap();
    let (closed, closed_at, retried) = srv.join().unwrap();
    clear_runtime_record(&base);
    let return_elapsed = returned_at.saturating_duration_since(canceled_at);
    let close_elapsed = closed_at.saturating_duration_since(canceled_at);
    eprintln!("oauth_refresh_cancel: return={return_elapsed:?} close={close_elapsed:?}");
    assert_eq!(res, Err(CANCELED));
    assert!(
        return_elapsed <= CANCEL_BOUND,
        "returned in {return_elapsed:?} after cancel"
    );
    assert!(closed, "refresh TCP socket stayed open after cancel");
    assert!(
        close_elapsed <= CLOSE_BOUND,
        "refresh socket closed in {close_elapsed:?} after cancel"
    );
    assert!(!retried, "unexpected retry after cancel");
}

fn assert_aborts_large_upload(
    label: &str,
    run: impl FnOnce(&Connection, &[u8], &AtomicBool) -> Res<()>,
) {
    let l = bind_clamped_listener(LARGE_RCVBUF_BYTES);
    let conn = Connection {
        url: format!("http://{}", l.local_addr().unwrap()),
        ..Default::default()
    };
    let wav = vec![0x55u8; LARGE_WAV_BYTES];
    let min_body_len = (LARGE_WAV_BYTES / 3) * 4;
    let (acc_tx, acc_rx) = mpsc::channel();
    let (drain_tx, drain_rx) = mpsc::channel();
    let srv = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        s.set_nonblocking(false).unwrap();
        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
        let mut one = [0u8; 1];
        while matches!(s.peek(&mut one), Err(e) if e.kind() == ErrorKind::Interrupted) {}
        let _ = acc_tx.send(());
        drain_rx.recv_timeout(Duration::from_secs(15)).unwrap();
        wait_peer_closed_counting(&mut s)
    });
    let flag = Arc::new(AtomicBool::new(false));
    let trigger_flag = Arc::clone(&flag);
    let (cancel_tx, cancel_rx) = mpsc::channel();
    let trigger = std::thread::spawn(move || {
        acc_rx.recv_timeout(Duration::from_secs(15)).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let canceled_at = Instant::now();
        trigger_flag.store(true, Ordering::Release);
        let _ = cancel_tx.send(canceled_at);
    });
    let res = run(&conn, &wav, &flag);
    let returned_at = Instant::now();
    std::thread::sleep(DRAIN_RELEASE_DELAY);
    let _ = drain_tx.send(());
    trigger.join().unwrap();
    let canceled_at = cancel_rx.recv().unwrap();
    let (closed, received, closed_at) = srv.join().unwrap();
    let return_elapsed = returned_at.saturating_duration_since(canceled_at);
    let close_elapsed = closed_at.saturating_duration_since(canceled_at);
    eprintln!(
        "large_upload({label}): return={return_elapsed:?} close={close_elapsed:?} received={received} min_body_len={min_body_len}"
    );
    assert_eq!(res, Err(CANCELED));
    assert!(
        return_elapsed <= CANCEL_BOUND,
        "{label}: returned in {return_elapsed:?} after cancel"
    );
    assert!(closed, "{label}: peer TCP socket stayed open after cancel");
    assert!(
        close_elapsed <= CLOSE_BOUND,
        "{label}: peer socket closed in {close_elapsed:?} after cancel"
    );
    assert!(
        received > 0,
        "{label}: expected partial upload before cancel"
    );
    // Windows AFD loopback buffers the full upload even with SO_RCVBUF = 32 KiB
    // (measured 16,777,410 B, return=4.50ms, close=59.23ms), so Windows relies on
    // the received > 0, CANCEL_BOUND, and CLOSE_BOUND assertions above.
    #[cfg(not(windows))]
    assert!(
        received < min_body_len,
        "{label}: upload flushed {received} >= {min_body_len} bytes after cancel"
    );
}

#[test]
fn cancel_aborts_large_upload_on_non_reading_peer() {
    deny_os_keychain();
    assert_aborts_large_upload("sync", |c, wav, f| {
        transcribe_wav_with_cancel(c, wav, None, f).map(|_| ())
    });
    assert_aborts_large_upload("in_tokio_rt", |c, wav, f| {
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async { transcribe_wav_with_cancel(c, wav, None, f).map(|_| ()) })
    });
}
