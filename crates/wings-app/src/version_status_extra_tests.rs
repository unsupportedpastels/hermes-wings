use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use serde_json::json;
use wings_protocol::api::Connection;
use wings_protocol::http_proxy::HttpProxyClient;
use wings_shell::model::StatusBarModel;

use super::{
    APP_VERSION, build_scoped_get_version, client_app_version, live_backend_version_with_timeout,
    resolve_client_app_version, sync_version_updates,
};
use crate::install_test_guards;
use crate::upstream::GatewayPortalUpstream;
use crate::upstream::bridge_ops::try_spawn_blocking_bridge_call;

fn serve_responses(
    responses: Vec<(&'static str, &'static str, &'static str)>,
) -> (String, thread::JoinHandle<()>) {
    // wings:loopback-only
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let base = format!("http://{}", listener.local_addr().expect("local addr"));
    let handle = thread::spawn(move || {
        for (expected_prefix, status, body) in responses {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(&mut sock);
            let mut req = String::new();
            while !req.ends_with("\r\n\r\n") {
                if reader.read_line(&mut req).expect("read request") == 0 {
                    break;
                }
            }
            assert!(
                req.starts_with(expected_prefix),
                "expected request {expected_prefix:?}, got {req:?}"
            );
            write!(
                sock,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("write response");
        }
    });
    (base, handle)
}

#[test]
fn resolve_client_app_version_prefers_non_empty_stamped_override() {
    assert_eq!(resolve_client_app_version(None), APP_VERSION);
    assert_eq!(resolve_client_app_version(Some("")), APP_VERSION);
    assert_eq!(resolve_client_app_version(Some("   \t\n")), APP_VERSION);
    assert_eq!(resolve_client_app_version(Some(" 0.27.3 ")), "0.27.3");
}

#[test]
fn sync_version_updates_never_fabricates_updates_when_absent() {
    for (connected, client, backend) in [
        (false, Some("0.1.0"), None),
        (true, Some("0.1.0"), None),
        (true, Some("0.1.0"), Some("unknown")),
        (true, Some("0.1.0"), Some("0.27.3")),
        (true, Some("  "), Some("  ")),
    ] {
        let mut bar = StatusBarModel {
            client_version: client.map(str::to_owned),
            backend_version: backend.map(str::to_owned),
            ..StatusBarModel::default()
        };
        sync_version_updates(&mut bar, connected);
        assert!(!bar.client_update_available);
        assert_eq!(bar.client_update_hint, None);
        assert!(!bar.backend_update_available);
        assert_eq!(bar.backend_update_hint, None);
    }
}

#[test]
fn get_version_reports_live_backend_version_and_empty_when_disconnected() {
    install_test_guards();
    let up = GatewayPortalUpstream::offline();
    let offline = up
        .handle_bridge_call("getVersion", &[])
        .expect("getVersion");
    assert_eq!(offline["appVersion"], client_app_version());
    assert_eq!(offline["backendVersion"], "");
    assert_eq!(offline["hermesRoot"], "");

    // Non-loopback HTTPS is never dialed while isolation guards are active.
    up.set_connection(Some(Connection {
        url: "https://gw.example.test".into(),
        ..Connection::default()
    }));
    assert_eq!(
        up.handle_bridge_call("getVersion", &[]).unwrap()["backendVersion"],
        ""
    );

    // Non-loopback HTTP is rejected without network traffic.
    up.set_connection(Some(Connection {
        url: "http://gw.example.test".into(),
        ..Connection::default()
    }));
    assert_eq!(
        up.handle_bridge_call("getVersion", &[]).unwrap()["backendVersion"],
        ""
    );

    // Connected loopback gateway: reads /api/status, falls back to /api/health, drops "unknown".
    let (base, handle) = serve_responses(vec![
        ("GET /api/status ", "200 OK", r#"{"version":"0.27.1"}"#),
        (
            "GET /api/status ",
            "500 Internal Server Error",
            r#"{"error":"boom"}"#,
        ),
        (
            "GET /api/health ",
            "200 OK",
            r#"{"display_version":"v0.27.2","version":"0.27.1"}"#,
        ),
        ("GET /api/status ", "200 OK", r#"{"version":"unknown"}"#),
        ("GET /api/health ", "200 OK", r#"{"version":"   "}"#),
    ]);
    up.set_connection(Some(Connection {
        url: base,
        ..Connection::default()
    }));

    let v1 = up.handle_bridge_call("getVersion", &[]).unwrap();
    assert_eq!(v1["backendVersion"], "0.27.1");
    assert_eq!(v1["appVersion"], client_app_version());
    assert_eq!(v1["hermesRoot"], "");

    let v2 = up.handle_bridge_call("getVersion", &[]).unwrap();
    assert_eq!(v2["backendVersion"], "v0.27.2");

    let v3 = up.handle_bridge_call("getVersion", &[]).unwrap();
    assert_eq!(v3["backendVersion"], "");
    handle.join().expect("server thread");

    // Disconnecting clears backendVersion back to "".
    up.set_connection(None);
    let disconnected = up.handle_bridge_call("getVersion", &[json!({})]).unwrap();
    assert_eq!(disconnected["backendVersion"], "");

    // Direct call with `denied = false` still stays empty for `hermesRoot` under test guards.
    let direct = build_scoped_get_version(&up, &[], false);
    assert_eq!(direct["backendVersion"], "");
    assert_eq!(direct["hermesRoot"], "");
}

#[test]
fn get_version_routes_scope_offloads_blocking_and_enforces_timeout() {
    install_test_guards();
    let dir = std::env::temp_dir().join(format!("wings-ver-scope-{}", std::process::id()));
    let _ = (std::fs::remove_dir_all(&dir), std::fs::create_dir_all(&dir));

    let spawn_counted = |ver: &'static str, expect_header: Option<&'static str>| {
        // wings:loopback-only
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let base = format!("http://{}", listener.local_addr().expect("local addr"));
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        listener.set_nonblocking(true).expect("nonblocking");
        let handle = thread::spawn(move || {
            let body = format!(r#"{{"version":"{ver}"}}"#);
            loop {
                if stop_rx.try_recv().is_ok() {
                    break;
                }
                match listener.accept() {
                    Ok((mut sock, _)) => {
                        hits_bg.fetch_add(1, Ordering::AcqRel);
                        sock.set_nonblocking(false).expect("blocking sock");
                        let mut reader = BufReader::new(&mut sock);
                        let mut req = String::new();
                        while !req.ends_with("\r\n\r\n") {
                            if reader.read_line(&mut req).expect("read req") == 0 {
                                break;
                            }
                        }
                        assert!(!req.contains("tok-active-a"), "leaked active token: {req}");
                        if let Some(hdr) = expect_header {
                            assert!(
                                req.to_ascii_lowercase().contains(&hdr.to_ascii_lowercase()),
                                "missing header {hdr:?} in {req:?}"
                            );
                        }
                        write!(
                            sock,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .expect("write resp");
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("accept failed: {e}"),
                }
            }
        });
        (base, hits, stop_tx, handle)
    };

    let (base_a, hits_a, stop_a, h_a) = spawn_counted("0.28.1", None);
    let (base_b, hits_b, stop_b, h_b) = spawn_counted("0.28.2", None);
    let (base_c, hits_c, stop_c, h_c) = spawn_counted("0.28.3", Some("x-hermes-profile: work"));

    let up = Arc::new(GatewayPortalUpstream::offline());
    up.set_connection_store_dir(dir.clone());
    assert!(try_spawn_blocking_bridge_call(&up, "getVersion", &[]).is_none());
    assert!(try_spawn_blocking_bridge_call(&up, "getVersion", &[json!({})]).is_none());

    // Save remote, profile-override, SSH, and HTTPS entries.
    for payload in [
        json!({ "id": "rem-b", "kind": "remote", "url": base_b }),
        json!({ "id": "rem-work", "kind": "remote", "url": base_c, "profile": "work" }),
        json!({ "id": "ssh-1", "kind": "ssh", "host": "dev.example.test" }),
        json!({ "id": "rem-tls", "kind": "remote", "url": "https://tls.example.test" }),
    ] {
        assert_eq!(
            up.handle_bridge_call("connections.save", &[payload])
                .unwrap()["ok"],
            true
        );
    }

    // Connect active gateway A without token header leaking to B/C.
    let (base_a_tok, h_a_tok) = serve_responses(vec![(
        "GET /api/status ",
        "200 OK",
        r#"{"version":"0.28.0"}"#,
    )]);
    up.set_connection(Some(Connection {
        url: base_a_tok,
        token: "tok-active-a".into(),
        ..Connection::default()
    }));
    // Explicit connectionId routes to B (without sending active A's token or hitting A).
    let scoped_b = up
        .handle_bridge_call("getVersion", &[json!({ "connectionId": "rem-b" })])
        .unwrap();
    assert_eq!(scoped_b["backendVersion"], "0.28.2");
    assert_eq!(hits_b.load(Ordering::Acquire), 1);

    // Profile with a saved remote override routes to C and carries X-Hermes-Profile.
    let scoped_work = up
        .handle_bridge_call("getVersion", &[json!({ "profile": "work" })])
        .unwrap();
    assert_eq!(scoped_work["backendVersion"], "0.28.3");
    assert_eq!(hits_c.load(Ordering::Acquire), 1);

    // Unknown, SSH, TLS-under-denied, and control-char scopes never fall back to active A.
    for bad in [
        json!({ "connectionId": "missing" }),
        json!({ "connectionId": "ssh-1" }),
        json!({ "connectionId": "rem-tls" }),
        json!({ "connectionId": "bad\nid" }),
        json!({ "profile": "bad\nid" }),
    ] {
        assert_eq!(
            up.handle_bridge_call("getVersion", std::slice::from_ref(&bad))
                .unwrap()["backendVersion"],
            "",
            "scope={bad}"
        );
    }

    // Now consume A's single response via unscoped call to verify A was untouched above.
    assert_eq!(
        up.handle_bridge_call("getVersion", &[]).unwrap()["backendVersion"],
        "0.28.0"
    );
    h_a_tok.join().expect("active server thread");

    // `connectionId: "local"` matches loopback active A, but never a remote HTTPS active gateway.
    up.set_connection(Some(Connection {
        url: base_a,
        ..Connection::default()
    }));
    assert_eq!(
        up.handle_bridge_call("getVersion", &[json!({ "connectionId": "local" })])
            .unwrap()["backendVersion"],
        "0.28.1"
    );
    assert_eq!(hits_a.load(Ordering::Acquire), 1);

    up.set_connection(Some(Connection {
        url: "https://remote.example.test".into(),
        ..Connection::default()
    }));
    let tls_rx = try_spawn_blocking_bridge_call(&up, "getVersion", &[]).expect("spawn rx");
    assert_eq!(tls_rx.try_recv().unwrap()["backendVersion"], "");
    assert_eq!(
        up.handle_bridge_call("getVersion", &[json!({ "connectionId": "local" })])
            .unwrap()["backendVersion"],
        ""
    );

    // Gated loopback server proves `try_spawn_blocking_bridge_call` offloads without blocking.
    // wings:loopback-only
    let gate_listener = TcpListener::bind("127.0.0.1:0").expect("bind gated");
    let gate_url = format!("http://{}", gate_listener.local_addr().expect("addr"));
    let (acc_tx, acc_rx) = mpsc::channel::<()>();
    let (rel_tx, rel_rx) = mpsc::channel::<()>();
    let gate_handle = thread::spawn(move || {
        let (mut sock, _) = gate_listener.accept().expect("accept");
        let mut reader = BufReader::new(&mut sock);
        let mut req = String::new();
        while !req.ends_with("\r\n\r\n") {
            if reader.read_line(&mut req).expect("read") == 0 {
                break;
            }
        }
        let _ = acc_tx.send(());
        let _ = rel_rx.recv();
        let body = r#"{"version":"0.28.9"}"#;
        let _ = write!(
            sock,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    });
    up.set_connection(Some(Connection {
        url: gate_url,
        ..Connection::default()
    }));
    let spawned_rx = try_spawn_blocking_bridge_call(&up, "getVersion", &[]).expect("spawned rx");
    acc_rx.recv().expect("server accepted");
    assert!(spawned_rx.try_recv().is_err());
    rel_tx.send(()).expect("release");
    assert_eq!(
        spawned_rx.recv_blocking().unwrap()["backendVersion"],
        "0.28.9"
    );
    gate_handle.join().expect("gate thread");

    // Hung gateway is aborted cleanly by the bounded timeout and returns "".
    // wings:loopback-only
    let hang_listener = TcpListener::bind("127.0.0.1:0").expect("bind hang");
    let hang_url = format!("http://{}", hang_listener.local_addr().expect("addr"));
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let hang_handle = thread::spawn(move || {
        let _sock = hang_listener.accept().ok();
        let _ = done_rx.recv();
    });
    let hang_client = HttpProxyClient::new(Connection {
        url: hang_url,
        ..Connection::default()
    })
    .unwrap();
    let timed_out = live_backend_version_with_timeout(
        Some(&hang_client),
        None,
        true,
        Duration::from_millis(50),
    );
    assert_eq!(timed_out, "");
    let _ = done_tx.send(());
    hang_handle.join().expect("hang thread");

    let _ = (stop_a.send(()), stop_b.send(()), stop_c.send(()));
    h_a.join().expect("h_a");
    h_b.join().expect("h_b");
    h_c.join().expect("h_c");
    let _ = std::fs::remove_dir_all(&dir);
}
