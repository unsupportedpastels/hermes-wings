use super::*;
use crate::core::history::tests::{online_client, rest_page};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::Barrier,
    thread::ThreadId,
};

fn read_head(stream: &mut TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        buf.push(byte[0]);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn write_json(stream: &mut TcpStream, status: &str, extra_header: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra_header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).unwrap();
    stream.flush().unwrap();
}

#[test]
fn cached_clients_are_lazy_reused_and_distinct() {
    // History shares the process-wide `http_proxy` client pool (avoid warming the
    // HTTPS slot here so `http_proxy::pool::tests` can observe its lazy initial state).
    let locals = [
        "http://127.0.0.1:8642",
        "http://localhost:8642",
        "https://[::1]:8642",
        "https://127.0.0.1:8642",
    ];
    let first_local =
        crate::http_proxy::cached_client(is_loopback(&Url::parse(locals[0]).unwrap())).unwrap();
    for raw in &locals[1..] {
        assert!(is_loopback(&Url::parse(raw).unwrap()));
        let next =
            crate::http_proxy::cached_client(is_loopback(&Url::parse(raw).unwrap())).unwrap();
        assert!(
            Arc::ptr_eq(&first_local, &next),
            "rebuilt loopback for {raw}"
        );
    }
    assert!(!is_loopback(
        &Url::parse("https://gateway.example.test").unwrap()
    ));
    assert!(!is_loopback(
        &Url::parse("https://localhost.example.test").unwrap()
    ));

    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            Arc::as_ptr(&crate::http_proxy::cached_client(true).unwrap()) as usize
        }));
    }
    let p0 = handles.remove(0).join().unwrap();
    let p1 = handles.remove(0).join().unwrap();
    assert_eq!(p0, p1);
    assert_eq!(p0, Arc::as_ptr(&first_local) as usize);
}

#[test]
fn poll_history_runs_on_wings_history_runtime_and_isolates_cached_requests() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let ok_body = rest_page(
        "s-rt",
        "default",
        json!([{"id": 1, "session_id": "s-rt", "role": "user", "content": "hi"}]),
        None,
    )
    .to_string();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = Arc::clone(&seen);
    let server = std::thread::spawn(move || {
        let (mut s1, _) = listener.accept().unwrap();
        seen_bg
            .lock()
            .unwrap()
            .push(read_head(&mut s1).to_ascii_lowercase());
        write_json(
            &mut s1,
            "200 OK",
            "Set-Cookie: sid=leak; Path=/\r\n",
            &ok_body,
        );
        let (mut s2, _) = listener.accept().unwrap();
        seen_bg
            .lock()
            .unwrap()
            .push(read_head(&mut s2).to_ascii_lowercase());
        write_json(&mut s2, "500 Internal Server Error", "", "{}");
    });

    let (mut c, _rx) = online_client("default");
    {
        let conn = c.connection.as_mut().unwrap();
        conn.url = base;
        conn.oauth = false;
        conn.token = "tok-a".into();
    }
    let (wake_tx, wake_rx) = mpsc::channel::<(Option<String>, ThreadId)>();
    c.tabs[0].chat.stored = "s-rt".into();
    c.tabs[0].history.request(Kind::Tail);
    let tx1 = wake_tx.clone();
    c.poll_history(move || {
        let _ = tx1.send((
            std::thread::current().name().map(str::to_owned),
            std::thread::current().id(),
        ));
    });
    let (name1, tid1) = wake_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    assert_eq!(name1.as_deref(), Some("wings-history"));
    c.poll_history(|| {});
    assert_eq!(c.tabs[0].chat.rows.len(), 1);

    c.connection.as_mut().unwrap().token = "tok-b".into();
    c.tabs[0].history.request(Kind::Tail);
    c.poll_history(move || {
        let _ = wake_tx.send((
            std::thread::current().name().map(str::to_owned),
            std::thread::current().id(),
        ));
    });
    let (name2, tid2) = wake_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    assert_eq!(name2.as_deref(), Some("wings-history"));
    assert_eq!(tid1, tid2);
    c.poll_history(|| {});
    assert_eq!(c.tabs[0].history.error, Some("History unavailable"));

    server.join().unwrap();
    let heads = seen.lock().unwrap();
    assert!(heads[0].contains("x-hermes-session-token: tok-a\r\n"));
    assert!(heads[1].contains("x-hermes-session-token: tok-b\r\n"));
    assert!(!heads[1].contains("tok-a"));
    assert!(!heads[1].contains("cookie:"));
}

#[test]
fn job_guard_disconnects_before_waking_on_panic() {
    let (tx, rx) = mpsc::sync_channel::<Result<Page, &'static str>>(1);
    let rx = Arc::new(Mutex::new(rx));
    let (done_tx, done_rx) = mpsc::channel();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let disconnected = matches!(
            rx.lock().unwrap().try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        );
        let name = std::thread::current().name().map(str::to_owned);
        let _ = done_tx.send((disconnected, name));
    });
    runtime().unwrap().spawn(async move {
        let _guard = JobGuard {
            tx: Some(tx),
            wake,
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        panic!("synthetic history worker panic");
    });
    let (disconnected, name) = done_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    assert!(disconnected);
    assert_eq!(name.as_deref(), Some("wings-history"));
}

#[test]
fn poll_history_caps_concurrency_and_drops_stale_binding() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (acc_tx, acc_rx) = mpsc::channel::<String>();
    let (rel_tx, rel_rx) = mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let mut held = Vec::new();
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let head = read_head(&mut stream);
            let sid = head
                .split_whitespace()
                .nth(1)
                .unwrap()
                .split('/')
                .nth(3)
                .unwrap()
                .to_owned();
            acc_tx.send(sid.clone()).unwrap();
            held.push((sid, stream));
        }
        rel_rx.recv_timeout(Duration::from_secs(15)).unwrap();
        for (sid, mut stream) in held {
            let body = rest_page(
                &sid,
                "default",
                json!([{"id": 1, "session_id": sid, "role": "user", "content": sid}]),
                None,
            )
            .to_string();
            write_json(&mut stream, "200 OK", "", &body);
        }
        let (mut stream, _) = listener.accept().unwrap();
        let head = read_head(&mut stream);
        let sid = head
            .split_whitespace()
            .nth(1)
            .unwrap()
            .split('/')
            .nth(3)
            .unwrap()
            .to_owned();
        acc_tx.send(sid.clone()).unwrap();
        rel_rx.recv_timeout(Duration::from_secs(15)).unwrap();
        let body = rest_page(
            &sid,
            "default",
            json!([{"id": 1, "session_id": sid, "role": "user", "content": sid}]),
            None,
        )
        .to_string();
        write_json(&mut stream, "200 OK", "", &body);
    });

    let (mut c, _rx) = online_client("default");
    {
        let conn = c.connection.as_mut().unwrap();
        conn.url = base;
        conn.oauth = false;
    }
    c.new_tab();
    c.new_tab();
    for (idx, sid) in ["s1", "s2", "s3"].into_iter().enumerate() {
        c.tabs[idx].chat.stored = sid.into();
        c.tabs[idx].history.request(Kind::Tail);
    }
    c.select(0);

    let (wake_tx, wake_rx) = mpsc::channel();
    let tx1 = wake_tx.clone();
    c.poll_history(move || {
        let _ = tx1.send(());
    });
    assert_eq!(c.reader.jobs.len(), 2);
    assert!(c.tabs[0].history.running.is_some());
    assert!(c.tabs[1].history.running.is_some());
    assert!(c.tabs[2].history.running.is_none());

    let mut started = vec![
        acc_rx.recv_timeout(Duration::from_secs(15)).unwrap(),
        acc_rx.recv_timeout(Duration::from_secs(15)).unwrap(),
    ];
    started.sort();
    assert_eq!(started, vec!["s1", "s2"]);
    assert!(acc_rx.recv_timeout(Duration::from_millis(50)).is_err());

    c.tabs[0].binding += 1;
    rel_tx.send(()).unwrap();
    wake_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    wake_rx.recv_timeout(Duration::from_secs(15)).unwrap();

    c.poll_history(move || {
        let _ = wake_tx.send(());
    });
    assert!(c.tabs[0].chat.rows.is_empty());
    assert_eq!(c.tabs[1].chat.rows.len(), 1);
    assert_eq!(c.reader.jobs.len(), 1);
    assert!(c.tabs[2].history.running.is_some());

    assert_eq!(acc_rx.recv_timeout(Duration::from_secs(15)).unwrap(), "s3");
    rel_tx.send(()).unwrap();
    wake_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    c.poll_history(|| {});
    assert_eq!(c.tabs[2].chat.rows.len(), 1);
    assert!(c.reader.jobs.is_empty());
    server.join().unwrap();
}
