//! The real dialers follow the system's proxy setting, and read it again for each connection.
//!
//! Its own process, because the reader of the system setting is process-wide.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Mutex, mpsc};
use std::time::Duration;

use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::net_proxy::{Proxy, ProxyKind, SystemProxy, set_system_reader};
use wings_protocol::ws_tunnel::open_upstream_ws;

static SETTING: Mutex<Option<Proxy>> = Mutex::new(None);

fn setting() -> SystemProxy {
    SystemProxy {
        https: SETTING.lock().unwrap().clone(),
        ..SystemProxy::default()
    }
}

/// A proxy that refuses every connection and reports what was asked of it.
fn proxy() -> (Proxy, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap().to_string();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for io in listener.incoming() {
            let mut io = io.unwrap();
            let (mut head, mut byte) = (Vec::new(), [0; 1]);
            while !head.ends_with(b"\r\n\r\n") && io.read_exact(&mut byte).is_ok() {
                head.push(byte[0]);
            }
            let _ = io.write_all(b"HTTP/1.1 407 No\r\nProxy-Authenticate: Basic\r\n\r\n");
            let _ = tx.send(String::from_utf8_lossy(&head).into_owned());
        }
    });
    let proxy = Proxy::parse(&format!("http://sam:secret@{at}"), ProxyKind::Http).unwrap();
    (proxy, rx)
}

#[test]
fn a_new_connection_uses_the_proxy_of_the_network_it_is_made_on() {
    // A proxy of the machine running the tests would come first.
    let taken = ["http", "https", "all"].iter().any(|kind| {
        let name = format!("{kind}_proxy");
        std::env::var(&name).is_ok() || std::env::var(name.to_uppercase()).is_ok()
    });
    assert!(!taken, "run this test without a proxy in the environment");
    set_system_reader(setting);
    let conn = Connection {
        url: "https://hermes.example.test".to_owned(),
        token: "synthetic".to_owned(),
        ..Connection::default()
    };
    let wait = Duration::from_secs(60);
    let (first, first_asked) = proxy();
    let (second, second_asked) = proxy();

    *SETTING.lock().unwrap() = Some(first);
    let refused = open_upstream_ws(&conn, "/api/ws", None, &[])
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("The proxy refused the sign-in."),
        "{refused}"
    );
    assert!(!refused.contains("secret"));
    let head = first_asked.recv_timeout(wait).unwrap();
    assert!(
        head.starts_with("CONNECT hermes.example.test:443 "),
        "{head}"
    );
    assert!(
        !head.contains("synthetic"),
        "the token is for the gateway only"
    );

    *SETTING.lock().unwrap() = Some(second);
    let (tx, rx) = wings_protocol::transport::start(|| {});
    tx.send(Command::Connect(conn)).unwrap();
    let head = second_asked.recv_timeout(wait).unwrap();
    assert!(
        head.starts_with("CONNECT hermes.example.test:443 "),
        "{head}"
    );
    let said = loop {
        if let Event::Disconnected(reason) = rx.recv_timeout(wait).unwrap() {
            break reason;
        }
    };
    assert!(said.contains("The proxy refused the sign-in."), "{said}");
    assert!(
        first_asked.try_recv().is_err(),
        "the old proxy is not asked again"
    );
}
