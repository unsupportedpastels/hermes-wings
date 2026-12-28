use super::{
    GatewayPortalUpstream, handle_bridge_call, normalize_remote_url, os_denied, probe_target,
    try_spawn_blocking_bridge_call,
};
use crate::install_test_guards;
use serde_json::{Value, json};
use std::io::ErrorKind;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const BAD_ID_MSG: &str = "Connection id contains invalid characters.";
static SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("wings-bops-val-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(std::fs::create_dir_all(&dir).is_ok());
    dir
}

#[test]
fn oauth_login_rejects_control_chars_in_connection_id() {
    install_test_guards();
    let up = Arc::new(GatewayPortalUpstream::offline());
    let url = "https://gateway.example.test/";
    let bad_ids = [
        "bad\0id",
        "bad\nid",
        "bad\rid",
        "bad\x1bid",
        "bad\x1fid",
        "bad\x7fid",
        "bad\u{0085}id",
        "\0",
        "\n",
        "\r",
        "\t",
        "\x0b",
        "local\n",
        "\nrem",
        "rem\r",
    ];
    for id in bad_ids {
        let args = [json!(url), json!({ "connectionId": id })];
        let Some(res) = handle_bridge_call(&up, "oauthLoginConnectionConfig", &args) else {
            panic!("oauthLoginConnectionConfig not handled");
        };
        assert_eq!(res["ok"], false, "accepted {id:?}");
        assert_eq!(res["connected"], false, "accepted {id:?}");
        assert_eq!(res["baseUrl"], "https://gateway.example.test");
        assert_eq!(res["error"], BAD_ID_MSG, "wrong error for {id:?}");

        let Some(rx) = try_spawn_blocking_bridge_call(&up, "oauthLoginConnectionConfig", &args)
        else {
            panic!("spawn returned None");
        };
        let Ok(spawned) = rx.try_recv() else {
            panic!("invalid connectionId {id:?} did not settle immediately");
        };
        assert_eq!(spawned["ok"], false);
        assert_eq!(spawned["error"], BAD_ID_MSG);

        let save_args = [json!({ "id": id, "kind": "ssh", "host": "h.example.test" })];
        let Some(saved) = handle_bridge_call(&up, "connections.save", &save_args) else {
            panic!("connections.save not handled");
        };
        assert_eq!(saved["ok"], false, "connections.save accepted {id:?}");
        assert_eq!(saved["error"], BAD_ID_MSG, "wrong save error for {id:?}");
    }

    for ok_id in [
        Value::Null,
        json!(""),
        json!("   "),
        json!("local"),
        json!("rem-1"),
        json!("  rem-1  "),
    ] {
        let args = [json!(url), json!({ "connectionId": ok_id })];
        let Some(res) = handle_bridge_call(&up, "oauthLoginConnectionConfig", &args) else {
            panic!("oauthLoginConnectionConfig not handled");
        };
        assert_eq!(res["ok"], false);
        assert!(
            res["error"]
                .as_str()
                .is_some_and(|e| e.contains("keychain")),
            "unexpected error for {ok_id:?}: {res}"
        );
    }
}

#[test]
fn normalize_remote_url_rejects_percent_and_dot_segments_on_http() {
    install_test_guards();
    for (raw, want) in [
        ("http://127.0.0.1:8642", "http://127.0.0.1:8642"),
        (
            "http://127.0.0.1:8642/hermes/",
            "http://127.0.0.1:8642/hermes",
        ),
        (
            "http://localhost:8642/v1.2/gw/",
            "http://localhost:8642/v1.2/gw",
        ),
        ("http://[::1]:8642/", "http://[::1]:8642"),
        (
            "https://gateway.example.test/hermes/",
            "https://gateway.example.test/hermes",
        ),
    ] {
        assert_eq!(normalize_remote_url(raw).as_deref(), Ok(want));
    }

    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
        panic!("bind failed");
    };
    assert!(listener.set_nonblocking(true).is_ok());
    let Ok(addr) = listener.local_addr() else {
        panic!("local_addr failed");
    };
    let up = GatewayPortalUpstream::offline();
    let suffixes = [
        "/.",
        "/..",
        "/a/..",
        "/a/../b",
        "/./hermes",
        "/a/./b",
        "/%2fadmin",
        "/%2e%2e/admin",
        "/%252e",
        "/%00",
    ];
    for suffix in suffixes {
        let raw = format!("http://{addr}{suffix}");
        assert!(normalize_remote_url(&raw).is_err(), "accepted {raw:?}");
        let Some(pr) = handle_bridge_call(&up, "probeConnectionConfig", &[json!(raw)]) else {
            panic!("probe not handled");
        };
        assert_eq!(pr["reachable"], false, "probe accepted {raw:?}");
        let Some(tr) = handle_bridge_call(
            &up,
            "testConnectionConfig",
            &[json!({ "mode": "remote", "remoteUrl": raw })],
        ) else {
            panic!("test not handled");
        };
        assert_eq!(tr["ok"], false, "test accepted {raw:?}");
        assert!(matches!(
            listener.accept(),
            Err(e) if e.kind() == ErrorKind::WouldBlock
        ));
    }

    for bad in [
        "http://localhost:8642/a/..",
        "http://[::1]:8642/%2e",
        "http://[::1%25lo]:8642",
        "HTTP://127.0.0.1:8642/a/..",
        "https://gateway.example.test/a/..",
        "https://gateway.example.test/%2f",
        "http://198.51.100.10:8642",
    ] {
        assert!(normalize_remote_url(bad).is_err(), "accepted {bad:?}");
    }

    let leaky = format!("http://{addr}/%2e?token=demo-secret-1");
    let Some(pr) = handle_bridge_call(&up, "probeConnectionConfig", &[json!(leaky)]) else {
        panic!("probe not handled");
    };
    assert_eq!(pr["reachable"], false);
    assert!(!pr.to_string().contains("demo-secret-1"));
}

#[test]
fn probe_and_test_block_remote_urls_under_os_denied_but_allow_loopback() {
    install_test_guards();
    assert!(os_denied());
    for ok in [
        "http://127.0.0.1:8642",
        "http://127.0.0.1:8642/hermes/",
        "http://localhost:8642",
        "http://[::1]:8642",
    ] {
        assert!(probe_target(ok).is_ok(), "blocked loopback {ok:?}");
    }
    for blocked in [
        "https://gateway.example.test/",
        "https://198.51.100.10:8642",
        "https://127.0.0.1:8642",
    ] {
        let err = probe_target(blocked).err().unwrap_or_default();
        assert!(
            err.contains("isolated mode"),
            "unexpected result for {blocked:?}: {err:?}"
        );
    }

    let dir = temp_dir("os-denied");
    let up = GatewayPortalUpstream::offline();
    up.set_connection_store_dir(dir.clone());

    let Some(pr) = handle_bridge_call(
        &up,
        "probeConnectionConfig",
        &[json!("https://gateway.example.test/")],
    ) else {
        panic!("probe not handled");
    };
    assert_eq!(pr["reachable"], false);
    assert_eq!(pr["baseUrl"], "https://gateway.example.test");
    assert!(
        pr["error"]
            .as_str()
            .is_some_and(|e| e.contains("isolated mode"))
    );

    let Some(tr) = handle_bridge_call(
        &up,
        "testConnectionConfig",
        &[json!({
            "mode": "remote",
            "remoteUrl": "https://gateway.example.test/",
            "remoteToken": "demo-tok-redacted-9"
        })],
    ) else {
        panic!("test not handled");
    };
    assert_eq!(tr["ok"], false);
    assert_eq!(tr["reachable"], false);
    assert!(
        tr["error"]
            .as_str()
            .is_some_and(|e| e.contains("isolated mode"))
    );
    assert!(!tr.to_string().contains("demo-tok-redacted-9"));

    let Some(sv) = handle_bridge_call(
        &up,
        "connections.save",
        &[json!({
            "id": "gw",
            "kind": "remote",
            "url": "https://gateway.example.test/"
        })],
    ) else {
        panic!("save not handled");
    };
    assert_eq!(sv["ok"], true);

    let Some(bad_sv) = handle_bridge_call(
        &up,
        "connections.save",
        &[json!({
            "id": "trav",
            "kind": "remote",
            "url": "http://127.0.0.1:8642/a/.."
        })],
    ) else {
        panic!("save not handled");
    };
    assert_eq!(bad_sv["ok"], false);

    let Some(ct) = handle_bridge_call(&up, "connections.test", &[json!("gw")]) else {
        panic!("connections.test not handled");
    };
    assert_eq!(ct["ok"], false);
    assert_eq!(ct["reachable"], false);
    assert!(
        ct["error"]
            .as_str()
            .is_some_and(|e| e.contains("isolated mode"))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_store_surfaces_load_error_on_remove_and_set_primary() {
    install_test_guards();
    let dir = temp_dir("corrupt-store");
    let path = dir.join("connections.json");
    let raw = b"{not-valid-json";
    assert!(std::fs::write(&path, raw).is_ok());
    let up = GatewayPortalUpstream::offline();
    up.set_connection_store_dir(dir.clone());

    for (method, id) in [
        ("connections.remove", "rem-1"),
        ("connections.setPrimary", "rem-1"),
        ("connections.setPrimary", "local"),
    ] {
        let Some(res) = handle_bridge_call(&up, method, &[json!(id)]) else {
            panic!("{method} not handled");
        };
        assert_eq!(res["ok"], false, "{method}({id}) succeeded: {res}");
        let err = res["error"].as_str().unwrap_or_default();
        assert_ne!(err, "Connection not found.", "{method}({id}) hid error");
        assert!(
            err.contains("refusing to overwrite unreadable connections.json"),
            "{method}({id}) returned unexpected error: {err:?}"
        );
    }
    assert_eq!(std::fs::read(&path).ok().as_deref(), Some(raw.as_slice()));
    let _ = std::fs::remove_dir_all(&dir);
}
