use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use wings_protocol::credentials::{
    CREDENTIALS_FILE, CredentialStore, CryptoBackend, POLICY_FILE, RecordingKeychain,
    os_keychain_denied,
};

use super::super::{build_config_with, render_registry_with, try_spawn_blocking_bridge_call};
use super::secret::{
    apply_set_secret_storage_encryption, handle_set_secret_storage_encryption,
    probe_secure_token_storage_with, read_secret_storage_encryption_in,
    read_secret_storage_encryption_with_denied, spawn_set_with,
};
use super::{MAX_PENDING_LISTENERS, oauth_denied, try_handle};
use crate::install_test_guards;
use crate::upstream::GatewayPortalUpstream;
use crate::upstream::connection_store::{
    CONNECTIONS_FILE_NAME, ConnectionExtras, ConnectionStore, SavedConnection, StoredConnections,
    load_registry_from, save_registry_to,
};

static DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct ScratchDir(PathBuf);
impl ScratchDir {
    fn new(tag: &str) -> Self {
        let n = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("wings-conn-enc-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }
}
impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn call(up: &GatewayPortalUpstream, method: &str, args: &[Value]) -> Value {
    up.handle_bridge_call(method, args).expect(method)
}

fn ssh_conn(id: &str, host: &str) -> SavedConnection {
    SavedConnection {
        id: id.into(),
        label: host.into(),
        kind: "ssh".into(),
        url: host.into(),
        ..SavedConnection::default()
    }
}

fn extras_with_exec(enabled: bool) -> ConnectionExtras {
    ConnectionExtras {
        agent_exec: Some(enabled),
        ..ConnectionExtras::default()
    }
}

fn assert_reserved_err(res: &Value, expected_id: &str) {
    assert_eq!(
        res["ok"], false,
        "expected rejection for {expected_id}: {res}"
    );
    let msg = res["error"].as_str().expect("error string");
    assert!(
        msg.contains("reserved") && msg.contains(expected_id),
        "unexpected error for {expected_id}: {msg}"
    );
}

#[test]
fn mcp_oauth_max_pending_listeners_matches_eight() {
    assert_eq!(MAX_PENDING_LISTENERS, 8);
}

#[test]
fn secret_storage_encryption_stays_honest_and_inert_under_os_denied() {
    install_test_guards();
    assert!(os_keychain_denied() && oauth_denied());
    let dir = ScratchDir::new("enc-guard");
    let policy = dir.0.join(POLICY_FILE);
    let creds = dir.0.join(CREDENTIALS_FILE);
    let initial_policy = r#"{"on":true,"migrated":true}"#;
    let initial_creds = "{}";
    fs::write(&policy, initial_policy).unwrap();
    fs::write(&creds, initial_creds).unwrap();
    assert!(read_secret_storage_encryption_in(&dir.0));
    assert_eq!(
        try_handle(Some(&dir.0), "getSecretStorageEncryption", &[]),
        Some(json!({ "on": false }))
    );
    for args in [
        vec![json!(true)],
        vec![json!(false)],
        vec![json!("yes")],
        vec![],
    ] {
        let res = handle_set_secret_storage_encryption(Some(&dir.0), &args);
        assert_eq!(res["ok"], false, "args={args:?} res={res}");
        assert!(res["error"].as_str().is_some_and(|s| !s.is_empty()));
    }
    assert_eq!(fs::read_to_string(&policy).unwrap(), initial_policy);
    assert_eq!(fs::read_to_string(&creds).unwrap(), initial_creds);

    // Persisted policy is also masked to false in config/registry while os_keychain_denied().
    let up = GatewayPortalUpstream::offline();
    up.set_connection_store_dir(dir.0.clone());
    assert_eq!(
        call(&up, "getConnectionConfig", &[Value::Null])["secureTokenStorage"],
        false
    );
    assert_eq!(
        call(&up, "connections.list", &[])["secureTokenStorage"],
        false
    );
    assert!(!read_secret_storage_encryption_with_denied(
        Some(&dir.0),
        true
    ));
    assert!(!read_secret_storage_encryption_with_denied(None, true));
}

#[test]
fn bridge_conn_save_rejects_reserved_agent_exec_and_preserves_valid_rows() {
    install_test_guards();
    let dir = ScratchDir::new("conn-save");
    let file = dir.0.join(CONNECTIONS_FILE_NAME);
    let up = GatewayPortalUpstream::offline();
    up.set_connection_store_dir(dir.0.clone());

    for (raw_id, want) in [
        ("agent", "agent"),
        ("user", "user"),
        ("AGENT", "agent"),
        ("User", "user"),
        ("  agent  ", "agent"),
        (" UsEr ", "user"),
    ] {
        let res = call(
            &up,
            "connections.save",
            &[json!({
                "id": raw_id,
                "kind": "ssh",
                "label": "Box",
                "host": "box.example.test",
                "agentExec": true,
            })],
        );
        assert_reserved_err(&res, want);
    }
    for (label, want) in [
        ("Agent", "agent"),
        ("  USER  ", "user"),
        ("Agent!!!", "agent"),
    ] {
        let res = call(
            &up,
            "connections.save",
            &[json!({
                "kind": "ssh",
                "label": label,
                "host": "box.example.test",
                "agentExec": true,
            })],
        );
        assert_reserved_err(&res, want);
    }
    assert!(
        !file.exists(),
        "rejected saves must not create connections.json"
    );

    let ok_agent = call(
        &up,
        "connections.save",
        &[json!({
            "kind": "ssh",
            "label": "Agent",
            "host": "a.example.test",
            "agentExec": false,
        })],
    );
    assert_eq!(ok_agent["ok"], true);
    assert_eq!(ok_agent["connection"]["id"], "agent");
    assert!(ok_agent["connection"].get("agentExec").is_none());

    let ok_user = call(
        &up,
        "connections.save",
        &[json!({ "id": "user", "kind": "ssh", "host": "u.example.test" })],
    );
    assert_eq!(ok_user["ok"], true);
    assert!(ok_user["connection"].get("agentExec").is_none());

    let fail_enable = call(
        &up,
        "connections.save",
        &[json!({
            "id": "agent",
            "kind": "ssh",
            "label": "Renamed",
            "host": "changed.example.test",
            "agentExec": true,
        })],
    );
    assert_reserved_err(&fail_enable, "agent");
    let snap = load_registry_from(&file).unwrap();
    let agent_row = snap.entries.iter().find(|c| c.id == "agent").unwrap();
    assert_eq!(agent_row.label, "Agent");
    assert_eq!(agent_row.url, "a.example.test");
    assert!(!snap.extras.contains_key("agent"));

    let ok_agent2 = call(
        &up,
        "connections.save",
        &[json!({
            "kind": "ssh",
            "label": "Agent",
            "host": "a2.example.test",
            "agentExec": true,
        })],
    );
    assert_eq!(ok_agent2["ok"], true);
    assert_eq!(ok_agent2["connection"]["id"], "agent-2");
    assert_eq!(ok_agent2["connection"]["agentExec"], true);

    let ok_rtx = call(
        &up,
        "connections.save",
        &[json!({
            "id": "rtx",
            "kind": "SSH",
            "label": "RTX",
            "host": "rtx.example.test",
            "agentExec": true,
        })],
    );
    assert_eq!(ok_rtx["ok"], true);
    assert_eq!(ok_rtx["connection"]["agentExec"], true);

    let rename_rtx = call(
        &up,
        "connections.save",
        &[json!({ "id": "rtx", "kind": "ssh", "label": "Agent", "host": "rtx.example.test" })],
    );
    assert_eq!(rename_rtx["ok"], true);
    assert_eq!(rename_rtx["connection"]["id"], "rtx");
    assert_eq!(rename_rtx["connection"]["agentExec"], true);

    let cfg = call(
        &up,
        "saveConnectionConfig",
        &[json!({ "mode": "ssh", "sshHost": "rtx.example.test", "sshUser": "alice" })],
    );
    assert_eq!(cfg["sshUser"], "alice");
    let snap2 = load_registry_from(&file).unwrap();
    assert_eq!(snap2.extras["rtx"].agent_exec, Some(true));
    assert_eq!(snap2.extras["rtx"].ssh_user.as_deref(), Some("alice"));

    let to_remote = call(
        &up,
        "connections.save",
        &[json!({
            "id": "agent",
            "kind": "remote",
            "url": "https://a.example.test",
            "agentExec": true,
        })],
    );
    assert_eq!(to_remote["ok"], true);
    assert!(to_remote["connection"].get("agentExec").is_none());
    let back_to_ssh = call(
        &up,
        "connections.save",
        &[json!({
            "id": "agent",
            "kind": "ssh",
            "host": "a.example.test",
            "agentExec": true,
        })],
    );
    assert_reserved_err(&back_to_ssh, "agent");
    let snap3 = load_registry_from(&file).unwrap();
    assert_eq!(
        snap3.entries.iter().find(|c| c.id == "agent").unwrap().kind,
        "remote"
    );

    let mem = GatewayPortalUpstream::offline();
    assert_reserved_err(
        &call(
            &mem,
            "connections.save",
            &[json!({ "id": "user", "kind": "ssh", "host": "u.example.test", "agentExec": true })],
        ),
        "user",
    );
    let listed = call(&mem, "connections.list", &[]);
    assert_eq!(listed["connections"].as_array().unwrap().len(), 1);
}

#[test]
fn connection_store_direct_save_load_and_json_enforce_reserved_agent_exec() {
    let dir = ScratchDir::new("store-direct");
    let file = dir.0.join(CONNECTIONS_FILE_NAME);

    for (id, key, kind) in [
        (" agent ", "agent", "ssh"),
        ("USER", "USER", "SSH"),
        ("agent", "agent", "ssh"),
    ] {
        let mut store = ConnectionStore::with_dir(dir.0.clone());
        let mut extras = BTreeMap::new();
        extras.insert(key.into(), extras_with_exec(true));
        let mut c = ssh_conn(id, "h.example.test");
        c.kind = kind.into();
        let err = store
            .save_all_with_extras(vec![c], extras, None)
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
        assert!(store.list().is_empty());
        assert!(!file.exists());
    }

    let direct_path = dir.0.join("direct.json");
    let mut extras = BTreeMap::new();
    extras.insert(" User ".into(), extras_with_exec(true));
    let mut c = ssh_conn(" User ", "u.example.test");
    c.kind = "SSH".into();
    let err = save_registry_to(
        &direct_path,
        &StoredConnections {
            entries: vec![c],
            extras,
            last_used: None,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    assert!(!direct_path.exists());

    let raw_doc = json!({
        "version": 2,
        "primary": "local",
        "connections": [
            { "id": "agent", "kind": "ssh", "host": "a.example.test", "agentExec": true },
            { "id": "USER", "kind": "ssh", "host": "u.example.test", "agent_exec": true },
            { "id": "rtx", "kind": "ssh", "host": "r.example.test", "agentExec": true }
        ]
    });
    fs::write(&file, raw_doc.to_string()).unwrap();
    let mut store = ConnectionStore::with_dir(dir.0.clone());
    let entries = store.list().to_vec();
    assert_eq!(entries.len(), 3);
    assert_eq!(store.extras_for("agent").agent_exec, None);
    assert_eq!(store.extras_for("USER").agent_exec, None);
    assert_eq!(store.extras_for("rtx").agent_exec, Some(true));
    store.save_all(entries).unwrap();
    let reloaded = load_registry_from(&file).unwrap();
    assert!(!reloaded.extras.contains_key("agent"));
    assert!(!reloaded.extras.contains_key("USER"));
    assert_eq!(reloaded.extras["rtx"].agent_exec, Some(true));

    let (_, parsed_reserved) = SavedConnection::from_desktop_json(&json!({
        "id": "Agent",
        "kind": "ssh",
        "host": "a.example.test",
        "agentExec": true,
    }))
    .unwrap();
    assert_eq!(parsed_reserved.agent_exec, None);

    let (_, parsed_ok) = SavedConnection::from_desktop_json(&json!({
        "id": "agent-1",
        "kind": "ssh",
        "host": "a.example.test",
        "agentExec": true,
    }))
    .unwrap();
    assert_eq!(parsed_ok.agent_exec, Some(true));

    let ext_true = extras_with_exec(true);
    assert!(
        ssh_conn("agent", "a.example.test")
            .to_desktop_json(&ext_true)
            .get("agentExec")
            .is_none()
    );
    assert!(
        ssh_conn(" USER ", "u.example.test")
            .to_desktop_json(&ext_true)
            .get("agentExec")
            .is_none()
    );
    assert_eq!(
        ssh_conn("rtx", "r.example.test").to_desktop_json(&ext_true)["agentExec"],
        true
    );
}

#[test]
fn set_secret_storage_encryption_validates_args_and_preserves_disk_on_denial() {
    install_test_guards();
    assert!(os_keychain_denied() && oauth_denied());
    let dir = ScratchDir::new("enc-validate");
    let policy = dir.0.join(POLICY_FILE);
    let creds = dir.0.join(CREDENTIALS_FILE);

    // Absent policy reads as false and is never created by handle_set_secret_storage_encryption.
    assert!(!read_secret_storage_encryption_in(&dir.0));
    for bad_arg in [
        json!({ "enabled": true }),
        json!({ "enabled": false }),
        json!(null),
        json!(1),
        json!(0),
        json!("true"),
        json!([]),
    ] {
        let res = try_handle(
            Some(&dir.0),
            "setSecretStorageEncryption",
            std::slice::from_ref(&bad_arg),
        )
        .expect("handled");
        assert_eq!(res["ok"], false, "arg={bad_arg} res={res}");
        let err = res["error"].as_str().expect("error string");
        assert!(err.contains("boolean"), "arg={bad_arg} err={err}");
    }
    assert!(!policy.exists() && !creds.exists());

    // Corrupt, oversized, and wrong-type policy files read as false and stay untouched on toggle.
    let corrupt_creds = "{bad-creds";
    fs::write(&creds, corrupt_creds).unwrap();
    let oversized_policy = format!(r#"{{"on":true,"pad":"{}"}}"#, "x".repeat(4096));
    for raw_policy in ["{bad-policy", r#"{"on":"true"}"#, oversized_policy.as_str()] {
        fs::write(&policy, raw_policy).unwrap();
        assert!(!read_secret_storage_encryption_in(&dir.0));
        for requested in [true, false] {
            let res = handle_set_secret_storage_encryption(Some(&dir.0), &[json!(requested)]);
            assert_eq!(res["ok"], false);
            assert!(res["error"].as_str().is_some_and(|s| !s.is_empty()));
        }
        assert_eq!(fs::read_to_string(&policy).unwrap(), raw_policy);
        assert_eq!(fs::read_to_string(&creds).unwrap(), corrupt_creds);
    }

    // Corrupt credentials.json also fails cleanly when not denied, without altering the file.
    let corrupt_kc: Arc<dyn CryptoBackend> = Arc::new(RecordingKeychain::default());
    let corrupt_res =
        apply_set_secret_storage_encryption(Some(&dir.0), &[json!(true)], false, |d| {
            CredentialStore::with_keychain(d, Arc::clone(&corrupt_kc))
        });
    assert_eq!(corrupt_res["ok"], false);
    assert!(corrupt_res["error"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(fs::read_to_string(&creds).unwrap(), corrupt_creds);
}

#[test]
fn set_secret_storage_encryption_toggles_policy_and_updates_secure_token_storage() {
    install_test_guards();
    assert!(os_keychain_denied());
    let dir = ScratchDir::new("enc-toggle");
    let up = GatewayPortalUpstream::offline();
    up.set_connection_store_dir(dir.0.clone());
    let ext = ConnectionExtras::default();
    let cfg_secure = |denied| {
        build_config_with(Some(&up), Some(&dir.0), None, &ext, None, denied)["secureTokenStorage"]
            .clone()
    };
    let reg_secure = |denied| render_registry_with(&up, denied)["secureTokenStorage"].clone();

    let kc: Arc<dyn CryptoBackend> = Arc::new(RecordingKeychain::default());
    let url = "https://gw.example.test";
    let token = "demo-session-token-8642";
    {
        let mut seed = CredentialStore::with_keychain(dir.0.clone(), Arc::clone(&kc));
        seed.save_session_token_checked(url, token, true)
            .expect("seed plain token");
    }
    assert!(!read_secret_storage_encryption_in(&dir.0));
    // Opt-out (default): Desktop reports `secureTokenStorage: true` without probing keychain.
    assert_eq!(cfg_secure(false), true);
    assert_eq!(reg_secure(false), true);

    // Enable encryption: persists policy `on: true`, returns `{ on: true }`, encrypts stored token.
    let enable = apply_set_secret_storage_encryption(Some(&dir.0), &[json!(true)], false, |d| {
        CredentialStore::with_keychain(d, Arc::clone(&kc))
    });
    assert_eq!(enable, json!({ "on": true }));
    assert!(read_secret_storage_encryption_in(&dir.0));
    assert!(read_secret_storage_encryption_with_denied(
        Some(&dir.0),
        false
    ));
    assert_eq!(cfg_secure(false), true);
    assert_eq!(reg_secure(false), true);
    // While os_keychain_denied() is active, secureTokenStorage stays false.
    assert_eq!(cfg_secure(true), false);
    assert_eq!(reg_secure(true), false);
    assert_eq!(
        call(&up, "getConnectionConfig", &[Value::Null])["secureTokenStorage"],
        false
    );
    assert_eq!(
        call(&up, "connections.list", &[])["secureTokenStorage"],
        false
    );
    let encrypted_raw = fs::read_to_string(dir.0.join(CREDENTIALS_FILE)).unwrap();
    assert!(!encrypted_raw.contains(token));
    assert!(encrypted_raw.contains("\"keychain\""));

    // No-op repeat preserves `{ on: true }`.
    let repeat_on = apply_set_secret_storage_encryption(Some(&dir.0), &[json!(true)], false, |d| {
        CredentialStore::with_keychain(d, Arc::clone(&kc))
    });
    assert_eq!(repeat_on, json!({ "on": true }));

    // Disable encryption: persists policy `on: false`, returns `{ on: false }`, keeps token readable.
    let disable = apply_set_secret_storage_encryption(Some(&dir.0), &[json!(false)], false, |d| {
        CredentialStore::with_keychain(d, Arc::clone(&kc))
    });
    assert_eq!(disable, json!({ "on": false }));
    assert!(!read_secret_storage_encryption_in(&dir.0));
    // Opt-out (default): Desktop reports `secureTokenStorage: true` without probing keychain.
    assert_eq!(cfg_secure(false), true);
    assert_eq!(reg_secure(false), true);
    let reloaded = CredentialStore::with_keychain(dir.0.clone(), Arc::clone(&kc));
    assert_eq!(reloaded.load_session_token(url).as_deref(), Some(token));

    // Failing keychain leaves policy false and never leaks the stored token.
    let fail_kc: Arc<dyn CryptoBackend> = Arc::new(RecordingKeychain::failing());
    let failed = apply_set_secret_storage_encryption(Some(&dir.0), &[json!(true)], false, |d| {
        CredentialStore::with_keychain(d, Arc::clone(&fail_kc))
    });
    assert_eq!(failed["ok"], false);
    let err = failed["error"].as_str().expect("error");
    assert!(!err.is_empty() && !err.contains(token));
    assert!(!read_secret_storage_encryption_in(&dir.0));

    // Relative directory and symlinked policy/directory are rejected before mutating.
    let rel = apply_set_secret_storage_encryption(
        Some(std::path::Path::new("rel/dir")),
        &[json!(true)],
        false,
        |_| panic!("must not open relative credential dir"),
    );
    assert_eq!(rel["ok"], false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link_dir = dir.0.join("linked-dir");
        symlink(&dir.0, &link_dir).unwrap();
        let sym_res =
            apply_set_secret_storage_encryption(Some(&link_dir), &[json!(true)], false, |_| {
                panic!("must not open symlinked credential dir")
            });
        assert_eq!(sym_res["ok"], false);
    }
}

#[test]
fn probe_secure_token_storage_matches_desktop_and_spawns_set_off_thread() {
    install_test_guards();
    let dir = ScratchDir::new("probe-spawn");
    let policy = dir.0.join(POLICY_FILE);

    // Opt-out (missing, explicit false, or corrupt): returns true without probing keychain.
    for raw in [None, Some(r#"{"on":false,"migrated":true}"#), Some("{bad")] {
        match raw {
            Some(text) => fs::write(&policy, text).unwrap(),
            None => {
                let _ = fs::remove_file(&policy);
            }
        }
        let mut probes = 0usize;
        let ok = probe_secure_token_storage_with(Some(&dir.0), false, || {
            probes += 1;
            false
        });
        assert!(ok, "policy={raw:?} must report true when opted out");
        assert_eq!(probes, 0, "policy={raw:?} must not probe keychain");
        // Under os_keychain_denied() (`denied = true`), stays false without probing.
        assert!(!probe_secure_token_storage_with(Some(&dir.0), true, || {
            probes += 1;
            true
        }));
        assert_eq!(probes, 0);
    }

    // Opt-in (`on: true`): probes keychain availability when not denied; stays false when denied.
    fs::write(&policy, r#"{"on":true,"migrated":true}"#).unwrap();
    let mut probes = 0usize;
    assert!(probe_secure_token_storage_with(Some(&dir.0), false, || {
        probes += 1;
        true
    }));
    assert!(!probe_secure_token_storage_with(
        Some(&dir.0),
        false,
        || {
            probes += 1;
            false
        }
    ));
    assert_eq!(probes, 2);
    assert!(!probe_secure_token_storage_with(Some(&dir.0), true, || {
        probes += 1;
        true
    }));
    assert_eq!(probes, 2);

    // `try_spawn_blocking_bridge_call` handles `setSecretStorageEncryption` and settles immediately when denied.
    let up = Arc::new(GatewayPortalUpstream::offline());
    up.set_connection_store_dir(dir.0.clone());
    let denied_rx =
        try_spawn_blocking_bridge_call(&up, "setSecretStorageEncryption", &[json!(true)])
            .expect("spawn rx");
    assert_eq!(denied_rx.try_recv().unwrap()["ok"], false);
    let bad_rx = spawn_set_with(Some(dir.0.clone()), &[json!("yes")], false, |_| {
        panic!("must not open store for invalid arg")
    });
    assert_eq!(bad_rx.try_recv().unwrap()["ok"], false);

    // When not denied, `spawn_set_with` executes on the dedicated `"wings-secret-enc"` worker thread.
    let caller = std::thread::current().id();
    let (enter_tx, enter_rx) = std::sync::mpsc::channel();
    let (rel_tx, rel_rx) = std::sync::mpsc::channel::<()>();
    let kc: Arc<dyn CryptoBackend> = Arc::new(RecordingKeychain::default());
    let rx = spawn_set_with(Some(dir.0.clone()), &[json!(false)], false, move |d| {
        let cur = std::thread::current();
        let _ = enter_tx.send((cur.id(), cur.name().map(str::to_owned)));
        let _ = rel_rx.recv();
        CredentialStore::with_keychain(d, kc)
    });
    let (worker_id, worker_name) = enter_rx.recv().expect("worker entered");
    assert_ne!(worker_id, caller);
    assert_eq!(worker_name.as_deref(), Some("wings-secret-enc"));
    assert!(rx.try_recv().is_err());
    rel_tx.send(()).expect("release worker");
    assert_eq!(rx.recv_blocking().unwrap(), json!({ "on": false }));
    assert!(!read_secret_storage_encryption_in(&dir.0));
}
