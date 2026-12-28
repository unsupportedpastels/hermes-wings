use super::bridge_ops::{
    default_project_dir_json, resolve_oauth_nous, set_default_project_dir_with, upsert,
};
#[cfg(unix)]
use super::connection_store::save_to;
use super::connection_store::{
    CONNECTIONS_FILE_NAME, CONNECTIONS_SCHEMA_VERSION, ConnectionStore, PendingConnectionApply,
    SavedConnection, StoredConnections, default_dir, delete_token, load_from, load_registry_from,
    load_token, load_token_with_store, save_registry_to, store_token, store_token_with_store,
};
use super::{GatewayPortalUpstream, open_external_url};
use crate::install_test_guards;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use wings_protocol::credentials::{CredentialStore, RecordingKeychain, os_keychain_denied};
use wings_webview::embed::{PortalUpstream, UpstreamError};
static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);
fn temp_store_dir(tag: &str) -> PathBuf {
    let n = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("wings-bridge-ops-{tag}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp store dir");
    dir
}
fn call(up: &dyn PortalUpstream, method: &str, arg: Value) -> Value {
    up.bridge_call(method, &[arg]).expect(method)
}
fn serve_ok(responses: Vec<(&'static str, Value)>) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let base = format!("http://{}", listener.local_addr().expect("local addr"));
    let handle = thread::spawn(move || {
        let mut captured = Vec::with_capacity(responses.len());
        for (expected_prefix, body) in responses {
            let (mut sock, _) = listener.accept().expect("accept loopback client");
            let mut reader = BufReader::new(&mut sock);
            let mut req = String::new();
            while !req.ends_with("\r\n\r\n") {
                if reader.read_line(&mut req).expect("read request line") == 0 {
                    break;
                }
            }
            assert!(
                req.starts_with(expected_prefix),
                "expected request starting with {expected_prefix:?}, got {req:?}"
            );
            captured.push(req);
            let payload = body.to_string();
            write!(
                sock,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            )
            .expect("write response");
        }
        captured
    });
    (base, handle)
}
#[test]
fn connection_store_round_trips_0600_and_never_writes_tokens() {
    install_test_guards();
    assert!(os_keychain_denied() && default_dir().is_none());
    let dir = temp_store_dir("store-rt");
    let mut store = ConnectionStore::with_dir(dir.clone());
    let mut entry = SavedConnection::default();
    (entry.id, entry.label, entry.kind) = ("gw".into(), "Remote Gateway".into(), "remote".into());
    entry.url = "https://user:pass@hub.example.test:443/?token=demo-query-secret-99#frag".into();
    (entry.auth_mode, entry.oauth_connected, entry.is_primary) = ("oauth".into(), true, true);
    store.save_all(vec![entry]).expect("save connections");
    let file_path = dir.join(CONNECTIONS_FILE_NAME);
    let raw = fs::read_to_string(&file_path).expect("read connections.json");
    assert!(
        !raw.contains("demo-query-secret-99")
            && !raw.contains("user:pass")
            && !raw.contains("#frag")
    );
    assert!(raw.contains("https://hub.example.test"));
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&file_path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let reloaded = load_from(&file_path).expect("reload connections");
    let r0 = &reloaded[0];
    assert!(reloaded.len() == 1 && r0.id == "gw" && r0.url == "https://hub.example.test");
    assert!(r0.auth_mode == "oauth" && r0.oauth_connected && r0.is_primary);
    // Keychain helpers stay inert no-ops while `os_keychain_denied()` is active.
    store_token("https://hub.example.test", false, "demo-bearer-token-1234").expect("no-op store");
    assert_eq!(load_token("https://hub.example.test", false), None);
    delete_token("https://hub.example.test", false);
    let _ = fs::remove_dir_all(&dir);
}
#[cfg(unix)]
#[test]
fn connection_store_refuses_symlinks_on_read_and_write() {
    install_test_guards();
    let dir = temp_store_dir("symlink");
    let target = dir.join("real.json");
    let link = dir.join(CONNECTIONS_FILE_NAME);
    fs::write(
        &target,
        br#"{"version":1,"primary":"local","connections":[]}"#,
    )
    .expect("seed");
    std::os::unix::fs::symlink(&target, &link).expect("create symlink");
    assert!(load_from(&link).is_err() && save_to(&link, &[]).is_err());
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn probe_connection_config_detects_oauth_for_nous_provider() {
    install_test_guards();
    let p = json!({ "providers": [{ "name": "nous", "display_name": "Nous Research", "supports_password": false }] });
    let s = json!({ "auth_required": true, "auth_flows": ["native_pkce"], "version": "2026.12.1" });
    let (base, handle) = serve_ok(vec![
        ("GET /api/status ", s),
        ("GET /api/auth/providers ", p),
    ]);
    let up = GatewayPortalUpstream::offline();
    let res = call(&up, "probeConnectionConfig", json!(base));
    handle.join().expect("server thread");
    assert!(res["reachable"] == true && res["authMode"] == "oauth" && res["baseUrl"] == base);
    assert!(res["version"] == "2026.12.1" && res["error"] == Value::Null);
    assert_eq!(
        res["providers"],
        json!([{ "name": "nous", "displayName": "Nous Research", "supportsPassword": false }])
    );
    // Non-loopback HTTP is rejected without outbound network access.
    let bad_url = "http://user:pw@remote.example.test/?token=secret-probe-42";
    let bad = call(&up, "probeConnectionConfig", json!(bad_url));
    assert!(bad["reachable"] == false && bad["authMode"] == "unknown");
    let raw = bad.to_string();
    assert!(!raw.contains("secret-probe-42") && !raw.contains("user:pw"));
}
#[test]
fn test_connection_config_exercises_status_and_ws_ticket_and_sanitizes_errors() {
    install_test_guards();
    let st = json!({ "auth_required": true, "version": "1.5.0" });
    let (base, handle) = serve_ok(vec![
        ("GET /api/status ", st),
        ("POST /api/auth/ws-ticket ", json!({ "ticket": "t-ok" })),
    ]);
    let up = GatewayPortalUpstream::offline();
    let p = json!({ "mode": "remote", "remoteUrl": base, "remoteAuthMode": "oauth", "remoteToken": "demo-oauth-bearer-5678" });
    let res = call(&up, "testConnectionConfig", p);
    let reqs = handle.join().expect("server thread");
    assert!(
        reqs[1]
            .to_ascii_lowercase()
            .contains("content-length: 0\r\n")
    );
    assert!(res["ok"] == true && res["reachable"] == true);
    assert!(res["version"] == "1.5.0" && res["error"] == Value::Null);
    // Token mode uses X-Hermes-Session-Token against /api/status and /api/auth/me (never ?token=).
    let ts = json!({ "auth_required": false, "version": "1.6.0" });
    let tm = json!({ "user_id": "local", "provider": "loopback" });
    let (tb, th) = serve_ok(vec![
        ("GET /hermes/api/status ", ts),
        ("GET /hermes/api/auth/me ", tm),
    ]);
    let tr = call(
        &up,
        "testConnectionConfig",
        json!({ "mode": "remote", "remoteUrl": format!("{tb}/hermes/"), "remoteAuthMode": "token", "remoteToken": "demo-sess-tok-4321" }),
    );
    for req in th.join().expect("token server thread") {
        let lower = req.to_ascii_lowercase();
        assert!(!req.contains("token="));
        assert!(lower.contains("x-hermes-session-token: demo-sess-tok-4321\r\n"));
    }
    assert_eq!(
        (tr["ok"].as_bool(), tr["reachable"].as_bool()),
        (Some(true), Some(true))
    );
    assert_eq!(
        (tr["baseUrl"].as_str(), tr["version"].as_str()),
        (Some(format!("{tb}/hermes").as_str()), Some("1.6.0"))
    );
    let ssh = call(&up, "testConnectionConfig", json!({ "mode": "ssh" }));
    assert_eq!(
        (ssh["ok"].as_bool(), ssh["sshError"].as_str()),
        (Some(false), Some("unreachable"))
    );
    let failed = call(
        &up,
        "testConnectionConfig",
        json!({ "mode": "remote", "remoteUrl": "https://hub.example.test/?token=demo-leak-9999", "remoteAuthMode": "token", "remoteToken": "demo-leak-9999" }),
    );
    assert_eq!(
        (failed["ok"].as_bool(), failed["reachable"].as_bool()),
        (Some(false), Some(false))
    );
    assert!(!failed.to_string().contains("demo-leak-9999"));
}
#[test]
fn save_and_apply_connection_config_persist_metadata_and_queue_apply() {
    install_test_guards();
    let dir = temp_store_dir("save-apply");
    let upstream = GatewayPortalUpstream::offline();
    upstream.set_connection_store_dir(dir.clone());
    let saved = call(
        &upstream,
        "saveConnectionConfig",
        json!({
            "mode": "remote", "remoteUrl": "https://gw.example.test/",
            "remoteAuthMode": "token", "remoteToken": "demo-session-token-7788",
        }),
    );
    assert_eq!(saved["mode"], "remote");
    assert_eq!(saved["remoteUrl"], "https://gw.example.test");
    assert!(saved["remoteAuthMode"] == "token" && saved["remoteTokenPlainText"] == false);
    assert!(
        saved["secureTokenStorage"] == false && upstream.take_pending_connection_apply().is_none()
    );
    let disk = fs::read_to_string(dir.join(CONNECTIONS_FILE_NAME)).expect("connections.json");
    assert!(!disk.contains("demo-session-token-7788") && disk.contains("https://gw.example.test"));
    let applied = call(
        &upstream,
        "applyConnectionConfig",
        json!({
            "mode": "remote", "remoteUrl": "https://gw.example.test",
            "remoteAuthMode": "token", "remoteToken": "demo-session-token-7788",
        }),
    );
    assert_eq!(applied["mode"], "remote");
    assert_eq!(applied["remoteUrl"], "https://gw.example.test");
    let pending = upstream
        .take_pending_connection_apply()
        .expect("queued apply");
    assert_eq!(
        pending,
        PendingConnectionApply {
            url: "https://gw.example.test".into(),
            token: "demo-session-token-7788".into(),
            oauth: false,
            mode: "remote".into(),
            profile: String::new(),
        }
    );
    assert!(!format!("{pending:?}").contains("demo-session-token-7788"));
    assert!(upstream.take_pending_connection_apply().is_none());
    let fetched = upstream
        .handle_bridge_call("getConnectionConfig", &[Value::Null])
        .expect("handled");
    assert_eq!(fetched["mode"], "remote");
    assert_eq!(fetched["remoteUrl"], "https://gw.example.test");
    assert_eq!(fetched["remoteTokenPlainText"], false);
    let mut act = wings_protocol::api::Connection::default();
    (act.url, act.oauth) = ("https://gw.example.test".into(), false);
    upstream.set_connection(Some(act));
    let lm = json!({ "mode": "local" });
    assert_eq!(
        call(&upstream, "saveConnectionConfig", lm.clone())["mode"],
        "local"
    );
    let loc = call(&upstream, "applyConnectionConfig", lm);
    assert!(loc["mode"] == "local" && loc["remoteUrl"] == "");
    assert_eq!(
        upstream.take_pending_connection_apply().unwrap().mode,
        "local"
    );
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn connections_crud_and_set_primary_queue_apply() {
    install_test_guards();
    let dir = temp_store_dir("crud");
    let upstream = GatewayPortalUpstream::offline();
    upstream.set_connection_store_dir(dir.clone());
    let initial = upstream
        .handle_bridge_call("connections.list", &[])
        .expect("handled");
    assert_eq!(initial["version"], 2);
    assert_eq!(initial["primary"], "local");
    assert_eq!(initial["connections"].as_array().expect("arr").len(), 1);
    let created = upstream
        .handle_bridge_call(
            "connections.save",
            &[json!({
                "kind": "remote",
                "label": "Homelab Box",
                "url": "https://lab.example.test/",
                "authMode": "oauth",
            })],
        )
        .expect("handled");
    assert_eq!(created["ok"], true);
    let id = created["connection"]["id"].as_str().expect("id").to_owned();
    assert_eq!(id, "homelab-box");
    assert_eq!(created["connection"]["url"], "https://lab.example.test");
    assert_eq!(
        created["registry"]["connections"]
            .as_array()
            .expect("arr")
            .len(),
        2
    );
    let primary = upstream
        .handle_bridge_call("connections.setPrimary", &[json!(id)])
        .expect("handled");
    assert_eq!(primary["ok"], true);
    assert_eq!(primary["registry"]["primary"], "homelab-box");
    let pending = upstream
        .take_pending_connection_apply()
        .expect("setPrimary queues apply");
    assert_eq!(pending.url, "https://lab.example.test");
    assert!(pending.oauth);
    assert_eq!(pending.mode, "remote");
    let cannot_remove_local = upstream
        .handle_bridge_call("connections.remove", &[json!("local")])
        .expect("handled");
    assert_eq!(cannot_remove_local["ok"], false);
    let removed = upstream
        .handle_bridge_call("connections.remove", &[json!("homelab-box")])
        .expect("handled");
    assert_eq!(removed["ok"], true);
    assert_eq!(removed["registry"]["primary"], "local");
    assert_eq!(
        removed["registry"]["connections"]
            .as_array()
            .expect("arr")
            .len(),
        1
    );
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn oauth_login_returns_safe_error_when_keychain_denied_and_logout_clears_flag() {
    install_test_guards();
    let dir = temp_store_dir("oauth");
    let upstream = GatewayPortalUpstream::offline();
    upstream.set_connection_store_dir(dir.clone());
    let login = upstream
        .handle_bridge_call(
            "oauthLoginConnectionConfig",
            &[json!("https://hub.example.test/")],
        )
        .expect("handled");
    assert_eq!(login["ok"], false);
    assert_eq!(login["connected"], false);
    assert_eq!(login["baseUrl"], "https://hub.example.test");
    assert!(login["error"].as_str().is_some_and(|e| !e.is_empty()));
    assert!(upstream.take_pending_connection_apply().is_none());
    let mut store = ConnectionStore::with_dir(dir.clone());
    store
        .save_all(vec![SavedConnection {
            id: "gw".into(),
            label: "Gateway".into(),
            kind: "remote".into(),
            url: "https://hub.example.test".into(),
            auth_mode: "oauth".into(),
            oauth_connected: true,
            profile: String::new(),
            is_primary: true,
        }])
        .expect("seed oauth entry");
    let logout = upstream
        .handle_bridge_call(
            "oauthLogoutConnectionConfig",
            &[json!("https://hub.example.test/")],
        )
        .expect("handled");
    let want =
        json!({ "ok": true, "connected": false, "remoteConfirmed": false, "replaced": false });
    assert_eq!(logout, want);
    let cfg = upstream
        .handle_bridge_call("getConnectionConfig", &[Value::Null])
        .expect("handled");
    assert_eq!(cfg["remoteOauthConnected"], false);
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn roster_snapshot_ssh_cloud_and_unknown_methods_follow_contract() {
    install_test_guards();
    let upstream = GatewayPortalUpstream::offline();
    assert!(upstream.get_roster_snapshot().is_none());
    assert!(upstream.handle_bridge_call("getAgentRoster", &[]).is_none());
    upstream.set_roster_snapshot(
        json!([{ "connectionId": "local", "profile": "atlas", "handle": "atlas" }]),
        json!([{ "connectionId": "local", "label": "This device", "kind": "local", "reachable": true }]),
    );
    let roster = upstream
        .handle_bridge_call("getAgentRoster", &[])
        .expect("roster snapshot");
    assert_eq!(roster["primaryConnectionId"], "local");
    assert_eq!(roster["agents"][0]["profile"], "atlas");
    assert_eq!(roster["sources"][0]["reachable"], true);
    upstream.set_roster_snapshot(json!([]), json!([]));
    assert!(upstream.handle_bridge_call("getAgentRoster", &[]).is_none());
    let dyn_up: &dyn PortalUpstream = &upstream;
    let portal = "https://portal.nousresearch.com";
    let empty_ssh = json!({ "hostname": null, "identityFile": null, "port": null, "user": null });
    assert_eq!(
        dyn_up.bridge_call("sshConfigHosts", &[]),
        Some(json!({ "hosts": [] }))
    );
    assert_eq!(call(dyn_up, "sshResolveHost", json!("box")), empty_ssh);
    let st = dyn_up.bridge_call("cloud.status", &[]).unwrap();
    assert_eq!(st, json!({ "portalBaseUrl": portal, "signedIn": false }));
    let idle = json!({ "cancelled": false });
    assert_eq!(dyn_up.bridge_call("cloud.cancelLogin", &[]), Some(idle));
    let stop = upstream.begin_oauth_attempt();
    let active = json!({ "cancelled": true });
    assert_eq!(dyn_up.bridge_call("cloud.cancelLogin", &[]), Some(active));
    assert!(stop.load(Ordering::Acquire));
    assert_eq!(
        dyn_up.bridge_call("connections.list", &[]).unwrap()["primary"],
        "local"
    );
    assert_eq!(
        dyn_up.bridge_call("settings.getDefaultProjectDir", &[]),
        Some(json!({ "defaultLabel": "", "dir": null, "resolvedCwd": "" }))
    );
    // Isolated mode opens no browser and says so instead of inventing an answer.
    for (method, args) in [
        ("cloud.login", json!(null)),
        ("cloud.discover", json!(null)),
        (
            "cloud.agentSignIn",
            json!("https://u:pw@agent.example.test/?token=secret-99"),
        ),
    ] {
        let out = call(dyn_up, method, args);
        let text = out["bridgeError"].as_str().unwrap_or("");
        assert!(
            !text.is_empty() && !out.to_string().contains("secret-99"),
            "{method}"
        );
    }
    assert!(dyn_up.bridge_call("unknownMethod", &[]).is_none());
    assert!(dyn_up.open_external("https://example.test/docs").is_ok());
    assert!(matches!(
        dyn_up.open_external("javascript:alert(1)"),
        Err(UpstreamError::Forbidden(_))
    ));
    assert!(upstream.take_last_open_external_error().is_some());
}
#[test]
fn subpath_normalization_oauth_nous_and_keychain_errors() {
    install_test_guards();
    let dir = temp_store_dir("subpath-kc");
    let up = GatewayPortalUpstream::offline();
    up.set_connection_store_dir(dir.clone());
    let raw = "https://HUB.EXAMPLE.TEST:443/hermes/";
    let norm = "https://hub.example.test/hermes";
    let bad = "https://hub.example.test/a/..";
    let sub = call(&up, "oauthLoginConnectionConfig", json!(raw));
    assert_eq!(sub["baseUrl"], norm);
    assert!(sub["error"].as_str().unwrap().contains("keychain"));
    let rej = call(&up, "oauthLoginConnectionConfig", json!(bad));
    assert!(rej["error"].as_str().unwrap().contains("HTTPS"));
    let payload = json!({ "mode": "remote", "remoteUrl": raw });
    let sv = call(&up, "saveConnectionConfig", payload.clone());
    assert_eq!(sv["remoteUrl"], norm);
    assert_eq!(
        call(&up, "applyConnectionConfig", payload)["remoteUrl"],
        norm
    );
    assert_eq!(up.take_pending_connection_apply().unwrap().url, norm);
    assert_eq!(
        call(&up, "probeConnectionConfig", json!(bad))["reachable"],
        false
    );
    let unused = "https://unused.example.test";
    assert!(resolve_oauth_nous(unused, Some("nous")));
    assert!(!resolve_oauth_nous(unused, Some("github")));
    let st = json!({ "auth_required": true });
    let pn = json!({ "providers": [{ "name": "nous", "supports_password": false }] });
    let pg = json!({ "providers": [{ "name": "github", "supports_password": false }] });
    let (pb, ph) = serve_ok(vec![
        ("GET /api/status ", st.clone()),
        ("GET /api/auth/providers ", pn),
        ("GET /api/status ", st),
        ("GET /api/auth/providers ", pg),
    ]);
    assert!(resolve_oauth_nous(&pb, None) && !resolve_oauth_nous(&pb, None));
    ph.join().expect("provider server");
    let ok_kc = Arc::new(RecordingKeychain::default());
    let mut ok_s = CredentialStore::with_keychain(dir.join("ok"), ok_kc);
    store_token_with_store(&mut ok_s, raw, false, "tok-abc12345").unwrap();
    let got = load_token_with_store(&ok_s, norm, false);
    assert_eq!(got.as_deref(), Some("tok-abc12345"));
    let bad_kc = Arc::new(RecordingKeychain::failing());
    let mut bad_s = CredentialStore::with_keychain(dir.join("bad"), bad_kc);
    for oauth in [false, true] {
        let err = store_token_with_store(&mut bad_s, raw, oauth, "secret-tok-999").unwrap_err();
        assert!(!err.is_empty() && !err.contains("secret-tok-999"));
    }
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn settings_default_project_dir_round_trips_clears_and_rejects_invalid() {
    install_test_guards();
    let up = GatewayPortalUpstream::offline();
    assert_eq!(
        up.bridge_call("settings.getDefaultProjectDir", &[]),
        Some(json!({ "defaultLabel": "", "dir": null, "resolvedCwd": "" }))
    );
    let guarded = call(&up, "settings.setDefaultProjectDir", json!("/srv/work"));
    assert_eq!(
        (&guarded["ok"], &guarded["dir"]),
        (&json!(false), &Value::Null)
    );
    assert!(guarded["error"].as_str().is_some_and(|e| !e.is_empty()));
    let stored = RefCell::new(None::<String>);
    let saves = Cell::new(0usize);
    let load = || stored.borrow().clone();
    let save_ok = |next: Option<String>| {
        saves.set(saves.get() + 1);
        *stored.borrow_mut() = next;
        true
    };
    assert_eq!(
        set_default_project_dir_with(&[json!("  /srv/work/demo  ")], load, save_ok),
        json!({ "dir": "/srv/work/demo" })
    );
    assert_eq!(saves.get(), 1);
    assert_eq!(
        default_project_dir_json(load()),
        json!({ "defaultLabel": "", "dir": "/srv/work/demo", "resolvedCwd": "/srv/work/demo" })
    );
    for bad in [
        "/srv/bad\0dir",
        "/srv/bad\ndir",
        "/srv/bad\rdir",
        "/srv/bad\x1bdir",
        "\t",
        "\0",
        "rel/path",
        "./here",
        "../up",
    ] {
        let res = set_default_project_dir_with(&[json!(bad)], load, save_ok);
        assert!(res["ok"] == false && res["dir"] == "/srv/work/demo");
        assert!(res["error"].as_str().is_some_and(|e| !e.is_empty()));
    }
    for bad in [json!(42), json!(true)] {
        assert!(set_default_project_dir_with(&[bad], load, save_ok)["ok"] == false);
    }
    assert_eq!(saves.get(), 1);
    let failed = set_default_project_dir_with(&[json!("/srv/work/next")], load, |_| false);
    assert_eq!(
        (&failed["ok"], &failed["dir"]),
        (&json!(false), &json!("/srv/work/demo"))
    );
    for clear in [
        vec![],
        vec![Value::Null],
        vec![json!("")],
        vec![json!("   ")],
    ] {
        *stored.borrow_mut() = Some("/srv/work/keep".into());
        assert_eq!(
            set_default_project_dir_with(&clear, load, save_ok),
            json!({ "dir": null })
        );
        assert_eq!(load(), None);
    }
}
#[test]
fn open_external_url_delegates_to_platform_validation_under_guards() {
    install_test_guards();
    assert!(wings_platform::real_web_view_denied());
    for good in [
        "https://example.test/docs?a=1#top",
        "  https://example.test/docs  ",
        "http://127.0.0.1:8642/health",
    ] {
        assert_eq!(open_external_url(good), Ok(()), "expected Ok for {good:?}");
    }
    for bad in [
        "",
        "   ",
        "mailto:ops@example.test",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,hi",
        "-https://example.test",
        "https://",
        "https://example.test/\0foo",
        "https://example.test/a\nb",
        "https://example.test/a\rb",
        "https://example.test/a\tb",
        "https://example.test/\x1b",
    ] {
        assert!(
            matches!(open_external_url(bad), Err(UpstreamError::Forbidden(_))),
            "expected Forbidden for {bad:?}"
        );
    }
    let up = GatewayPortalUpstream::offline();
    assert!(matches!(
        up.open_external("https://example.test/\0foo"),
        Err(UpstreamError::Forbidden(_))
    ));
    assert!(
        up.take_last_open_external_error()
            .is_some_and(|e| e.contains("control"))
    );
}
#[test]
fn connection_store_v1_compat_and_v2_ssh_cloud_round_trip() {
    install_test_guards();
    let dir = temp_store_dir("v1v2");
    let path = dir.join(CONNECTIONS_FILE_NAME);
    let v1 = json!({ "version": 1, "primary": "old", "connections": [{
        "id": "old", "label": "Old", "kind": "remote", "url": "https://old.example.test",
        "auth_mode": "token", "headers": { "Authorization": "Bearer drop-v1-hdr" }, "token": "drop-v1-tok",
    }] });
    fs::write(&path, v1.to_string()).unwrap();
    let lv1 = load_from(&path).expect("load v1");
    assert!(lv1.len() == 1 && lv1[0].is_primary && lv1[0].url == "https://old.example.test");
    for bad in [json!(3), json!("2"), json!(0)] {
        fs::write(
            &path,
            json!({ "version": bad, "connections": [] }).to_string(),
        )
        .unwrap();
        assert!(load_from(&path).is_err());
    }
    let sj = json!({ "id": "dev", "label": "Dev", "kind": "ssh", "host": "dev.example.test",
        "remoteProfile": "ops", "user": "alice", "port": 2222, "keyPath": "~/.ssh/id_ed25519",
        "remoteHermesPath": "/usr/local/bin/hermes", "lastUsedAt": 1_700_000_000_123u64 });
    let (ssh, mut se) = SavedConnection::from_desktop_json(&sj).unwrap();
    let cj = json!({ "id": "cld", "label": "Cloud", "kind": "cloud", "url": "https://cld.example.test", "org": "nous" });
    let (cld, ce) = SavedConnection::from_desktop_json(&cj).unwrap();
    let (entries, extras) = (
        vec![ssh.clone(), cld],
        [("dev".into(), se.clone()), ("cld".into(), ce)].into(),
    );
    let snap = StoredConnections {
        entries,
        extras,
        last_used: Some("dev".into()),
        ..Default::default()
    };
    save_registry_to(&path, &snap).unwrap();
    let raw = fs::read_to_string(&path).unwrap();
    let doc: Value = serde_json::from_str(&raw).unwrap();
    let (c0, c1) = (&doc["connections"][0], &doc["connections"][1]);
    assert!(doc["version"] == CONNECTIONS_SCHEMA_VERSION && doc["lastUsed"] == "dev");
    assert!(
        c0["sshUser"] == "alice"
            && c0["sshPort"] == 2222
            && c0["sshKeyPath"] == "~/.ssh/id_ed25519"
    );
    assert!(
        c0["sshRemoteHermesPath"] == "/usr/local/bin/hermes"
            && c0["lastUsedAt"] == 1_700_000_000_123u64
    );
    assert!(c1["cloudOrg"] == "nous" && c1.get("sshUser").is_none());
    assert!(!raw.contains("headers") && !raw.contains("drop-v1"));
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(load_registry_from(&path).unwrap(), snap);
    let rt = SavedConnection::from_desktop_json(&ssh.to_desktop_json(&se)).unwrap();
    se.last_used_at = None;
    assert_eq!(rt, (ssh, se));
    #[cfg(unix)]
    {
        let link = dir.join("link.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(load_registry_from(&link).is_err() && save_registry_to(&link, &snap).is_err());
    }
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn connections_set_last_used_update_managed_and_get_version() {
    install_test_guards();
    let dir = temp_store_dir("last-used");
    let up = GatewayPortalUpstream::offline();
    up.set_connection_store_dir(dir.clone());
    let bc = |m| up.handle_bridge_call(m, &[]);
    assert!(bc("settings.pickDefaultProjectDir").is_none());
    let ver = bc("getVersion").unwrap();
    let want_os = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        o => o,
    };
    assert!(ver["appVersion"] == env!("CARGO_PKG_VERSION") && ver["platform"] == want_os);
    let p = json!({ "kind": "ssh", "label": "Dev Box", "host": "dev.example.test", "user": "bob",
        "port": 2200, "keyPath": "~/.ssh/k", "remoteHermesPath": "/opt/hermes",
        "token": "demo-tok-drop", "headers": { "X-Secret": "demo-hdr-drop" } });
    let sv = call(&up, "connections.save", p);
    assert!(
        sv["ok"] == true && sv["connection"]["user"] == "bob" && sv["connection"]["port"] == 2200
    );
    let fp = dir.join(CONNECTIONS_FILE_NAME);
    let d = fs::read_to_string(&fp).unwrap();
    assert!(!d.contains("demo-tok-drop") && !d.contains("demo-hdr-drop") && !d.contains("headers"));
    assert!(
        !dir.join("secure-token-storage.json").exists() && !dir.join("credentials.json").exists()
    );
    assert_eq!(serde_json::from_str::<Value>(&d).unwrap()["version"], 2);
    assert!(call(&up, "connections.setLastUsed", json!("ghost"))["ok"] == false);
    assert!(bc("connections.setLastUsed").unwrap()["ok"] == false);
    let lu = call(&up, "connections.setLastUsed", json!({ "id": "dev-box" }));
    assert!(lu["ok"] == true && lu["registry"]["lastUsed"] == "dev-box");
    assert!(
        load_registry_from(&fp).unwrap().extras["dev-box"]
            .last_used_at
            .is_some()
    );
    assert!(
        call(&up, "connections.setLastUsed", json!("local"))["registry"]["lastUsed"] == "local"
    );
    call(&up, "connections.setLastUsed", json!("dev-box"));
    let (us, ul) = (
        call(&up, "connections.updateManaged", json!("dev-box")),
        call(&up, "connections.updateManaged", json!("local")),
    );
    assert!(
        us["ok"] == false
            && us["outcome"] == "refused"
            && us["skipReason"] == "unsupported-platform"
    );
    assert!(ul["ok"] == false && ul["outcome"] == "refused" && ul.get("skipReason").is_none());
    assert_ne!(us["correlationId"], ul["correlationId"]);
    assert!(call(&up, "connections.remove", json!("dev-box"))["registry"]["lastUsed"] == "local");
    let sp = json!({ "mode": "ssh", "sshHost": "h.example.test", "sshUser": "eve", "sshPort": 2222, "sshKeyPath": "~/.ssh/e" });
    let sc = call(&up, "saveConnectionConfig", sp);
    assert!(sc["sshUser"] == "eve" && sc["sshPort"] == 2222 && sc["sshKeyPath"] == "~/.ssh/e");
    let cp = json!({ "mode": "cloud", "remoteUrl": "https://c.example.test", "cloudOrg": "nous" });
    let cc = call(&up, "saveConnectionConfig", cp);
    assert!(cc["cloudOrg"] == "nous" && cc["sshUser"] == "");
    let c = |m, a| call(&up, m, a);
    for id in ["bad\x1fid", "bad\nid", "bad\0id"] {
        let a = json!({ "id": id, "kind": "ssh", "host": "h.t" });
        assert!(c("connections.save", a)["ok"] == false);
    }
    let bad_hosts = [
        "-oProxyCommand=id",
        "h\nProxyCommand id",
        "h -oFoo=1",
        "h\0",
    ];
    for h in bad_hosts {
        let a = json!({ "kind": "ssh", "host": h });
        assert!(c("connections.save", a)["ok"] == false);
    }
    let sp = json!({ "id": "ssh-p", "kind": "ssh", "host": "ok.test" });
    assert!(c("connections.save", sp)["ok"] == true);
    assert!(c("connections.setPrimary", json!("ssh-p"))["ok"] == true);
    let ap = json!({ "mode": "ssh", "sshHost": "ok2.test" });
    let _ = c("applyConnectionConfig", ap);
    assert!(up.take_pending_connection_apply().is_none());
    let miss = c("testConnectionConfig", json!({ "connectionId": "ghost" }));
    assert!(miss["ok"] == false && miss["error"] == "Connection not found.");
    let bp = json!({ "remoteUrl": "https://u:p@c.example.test/?token=x" });
    let bu = c("testConnectionConfig", bp);
    assert!(bu["ok"] == false && bu["baseUrl"] == "https://c.example.test");
    let up2 = GatewayPortalUpstream::offline();
    let dir2 = temp_store_dir("oauth-upsert");
    up2.set_connection_store_dir(dir2.clone());
    let w = json!({ "id": "wc", "kind": "cloud", "url": "https://w.example.test", "remoteProfile": "work" });
    assert!(call(&up2, "connections.save", w)["ok"] == true);
    let mut r = SavedConnection::default();
    (r.id, r.url, r.auth_mode) = ("wc".into(), "https://w.example.test".into(), "oauth".into());
    (r.oauth_connected, r.is_primary) = (true, true);
    let (s, _) = upsert(&up2, r.clone(), false, true, None).unwrap();
    assert!(s.kind == "cloud" && s.profile == "work" && !s.is_primary);
    (r.id, r.url) = (String::new(), "https://n.example.test".into());
    let (s2, _) = upsert(&up2, r, false, true, None).unwrap();
    assert!(s2.kind == "remote" && s2.profile.is_empty() && s2.is_primary);
    let _ = fs::remove_dir_all(&dir2);
    let _ = fs::remove_dir_all(&dir);
}
