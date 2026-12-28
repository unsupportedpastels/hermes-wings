use super::*;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    sync::Arc,
};

#[test]
fn oauth_and_session_tokens_persist_across_restarts() {
    let dir = TempPath::new("cred");
    let mut store = CredentialStore::open_dir(dir.0.clone());
    assert!(!store.policy().on);
    let tokens = NativeTokenSet {
        access_token: "acc-123".into(),
        refresh_token: "ref-456".into(),
        expires_at: 2_000_000_000,
        provider: "nous".into(),
        user_id: "user-1".into(),
        login_id: "login-1".into(),
    };
    store
        .save_oauth("https://gw.example.test/", tokens.clone())
        .unwrap();
    store
        .save_session_token("https://tok.example.test", "sess-xyz")
        .unwrap();
    store
        .set_active("gw", "https://gw.example.test", true)
        .unwrap();

    let reloaded = CredentialStore::open_dir(dir.0.clone());
    assert_eq!(reloaded.load_oauth("https://gw.example.test"), Some(tokens));
    assert_eq!(
        reloaded.load_session_token("https://tok.example.test/"),
        Some("sess-xyz".into())
    );
    let (active, conn) = reloaded.restore_active_connection().unwrap();
    let kept = (&*conn.url, &*conn.token);
    assert_eq!(kept, ("https://gw.example.test", "acc-123"));
    assert_eq!((&*active.id, conn.oauth), ("gw", true));
}

#[test]
fn keychain_encryption_toggle_reencodes_and_rolls_back_on_error() {
    let dir = TempPath::new("kc");
    let kc = Arc::new(RecordingKeychain::default());
    let mut store = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    store
        .save_session_token("https://gw.example.test", "super-secret")
        .unwrap();

    let policy = store.set_keychain_encryption(true).unwrap();
    assert!(policy.on);
    let raw = fs::read_to_string(dir.0.join(CREDENTIALS_FILE)).unwrap();
    assert!(!raw.contains("super-secret"));
    assert!(raw.contains("\"keychain\""));

    let reloaded = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert!(reloaded.policy().on);
    assert_eq!(
        reloaded.load_session_token("https://gw.example.test"),
        Some("super-secret".into())
    );

    let mut failing =
        CredentialStore::with_keychain(dir.0.clone(), Arc::new(RecordingKeychain::failing()));
    failing.policy.on = false;
    failing.cache.insert(
        "https://gw.example.test".into(),
        StoredRecord {
            session_token: Some("super-secret".into()),
            ..Default::default()
        },
    );
    assert!(failing.set_keychain_encryption(true).is_err());
    assert!(!failing.policy().on);
}

#[test]
fn native_refresh_rotates_and_persists_token() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut r = BufReader::new(&mut s);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            r.read_line(&mut headers).unwrap();
        }
        assert!(headers.starts_with("POST /auth/native/refresh "));
        let len = headers
            .lines()
            .find_map(|l| {
                l.to_lowercase()
                    .strip_prefix("content-length: ")
                    .and_then(|v| v.parse::<usize>().ok())
            })
            .unwrap_or(0);
        let mut body = vec![0; len];
        r.read_exact(&mut body).unwrap();
        let req: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(req["refresh_token"], "old-refresh");
        let resp = json!({
            "access_token": "new-access",
            "refresh_token": "new-refresh",
            "expires_at": 2_500_000_000_i64
        })
        .to_string();
        write!(
            s,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
            resp.len()
        )
        .unwrap();
    });

    let dir = TempPath::new("ref");
    let _store_dir = StoreDirGuard::set(Some(dir.0.clone()));
    let other = "https://other-gw.example.test";
    let mut store = CredentialStore::open_dir(dir.0.clone());
    store
        .save_oauth(
            &base,
            NativeTokenSet {
                access_token: "old-access".into(),
                refresh_token: "old-refresh".into(),
                expires_at: 10, // expired
                provider: "nous".into(),
                user_id: "u1".into(),
                ..Default::default()
            },
        )
        .unwrap();
    store.save_session_token(&base, "keep-sess").unwrap();
    store
        .save_headers(&base, vec![("X-Custom".into(), "keep-hdr".into())])
        .unwrap();
    store.save_session_token(other, "other-sess").unwrap();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let refreshed = rt
        .block_on(ensure_fresh_bearer(&base, "old-access", false))
        .unwrap();
    assert_eq!(refreshed.as_deref(), Some("new-access"));
    server.join().unwrap();

    let reloaded = CredentialStore::open_dir(dir.0.clone());
    let saved = reloaded.load_oauth(&base).unwrap();
    let tokens = (&*saved.access_token, &*saved.refresh_token);
    assert_eq!(tokens, ("new-access", "new-refresh"));
    assert_eq!(saved.expires_at, 2_500_000_000);
    assert_eq!(
        (saved.provider.as_str(), saved.user_id.as_str()),
        ("nous", "u1")
    );
    assert_eq!(
        reloaded.load_session_token(&base).as_deref(),
        Some("keep-sess")
    );
    assert_eq!(
        reloaded.load_headers(&base),
        vec![("X-Custom".into(), "keep-hdr".into())]
    );
    assert_eq!(
        reloaded.load_session_token(other).as_deref(),
        Some("other-sess")
    );

    clear_runtime_record(&base);
    clear_runtime_record(other);
}

fn write_disk(dir: &Path, policy: Option<SecretStoragePolicy>, envs: &[(&str, StoredEnvelope)]) {
    fs::create_dir_all(dir).unwrap();
    if let Some(policy) = policy {
        fs::write(dir.join(POLICY_FILE), serde_json::to_vec(&policy).unwrap()).unwrap();
    }
    let map: HashMap<String, StoredEnvelope> = envs
        .iter()
        .map(|(u, e)| ((*u).to_owned(), e.clone()))
        .collect();
    fs::write(
        dir.join(CREDENTIALS_FILE),
        serde_json::to_vec(&map).unwrap(),
    )
    .unwrap();
}

fn session_record(token: &str) -> String {
    serde_json::to_string(&StoredRecord {
        session_token: Some(token.into()),
        ..Default::default()
    })
    .unwrap()
}

#[test]
fn policy_off_save_read_and_sign_out_make_zero_keychain_calls() {
    let dir = TempPath::new("kc-off");
    let kc = Arc::new(RecordingKeychain::default());
    let url = "https://off.example.test";
    let mut store = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert!(!store.policy().on);
    store.save_session_token(url, "plain-secret").unwrap();
    store
        .save_oauth(
            url,
            NativeTokenSet {
                access_token: "acc".into(),
                refresh_token: "ref".into(),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .save_headers(url, vec![("CF-Access-Client-Id".into(), "id".into())])
        .unwrap();
    let raw = fs::read_to_string(dir.0.join(CREDENTIALS_FILE)).unwrap();
    assert!(raw.contains("\"encoding\":\"plain\"") && !raw.contains("\"keychain\""));

    let reloaded = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert_eq!(
        reloaded.load_session_token(url).as_deref(),
        Some("plain-secret")
    );
    assert_eq!(reloaded.load_oauth(url).unwrap().access_token, "acc");

    store.clear_oauth(url).unwrap();
    store.clear_url(url).unwrap();
    store.clear_active().unwrap();
    // A no-op toggle to the current (OFF) state must not probe the keychain either.
    store.set_keychain_encryption(false).unwrap();
    assert!(
        CredentialStore::with_keychain(dir.0.clone(), kc.clone())
            .load_session_token(url)
            .is_none()
    );
    assert_eq!(kc.calls(), Vec::<String>::new());
}

#[test]
fn policy_on_saves_reads_and_signs_out_through_keychain() {
    let dir = TempPath::new("kc-on");
    let kc = Arc::new(RecordingKeychain::default());
    let url = "https://on.example.test";
    let mut store = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    store.set_keychain_encryption(true).unwrap();
    assert!(kc.calls().is_empty(), "no records yet, nothing to encrypt");
    store.save_session_token(url, "kc-secret").unwrap();
    assert_eq!(kc.calls(), vec![format!("encrypt {url}")]);
    assert!(kc.contains(url));
    let raw = fs::read_to_string(dir.0.join(CREDENTIALS_FILE)).unwrap();
    assert!(!raw.contains("kc-secret"));

    let mut reloaded = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert_eq!(
        reloaded.load_session_token(url).as_deref(),
        Some("kc-secret")
    );
    assert_eq!(kc.calls().last().unwrap(), &format!("decrypt {url}"));

    reloaded.clear_url(url).unwrap();
    assert_eq!(kc.calls().last().unwrap(), &format!("delete {url}"));
    assert!(!kc.contains(url));
}

#[test]
fn keychain_encoded_record_is_deleted_from_keychain_on_sign_out() {
    let dir = TempPath::new("kc-del");
    let kc = Arc::new(RecordingKeychain::default());
    let kc_url = "https://kc.example.test";
    let plain_url = "https://plain.example.test";
    let env = kc.seed(kc_url, &session_record("kc-token"));
    write_disk(
        &dir.0,
        Some(SecretStoragePolicy {
            on: true,
            migrated: true,
        }),
        &[
            (kc_url, env),
            (
                plain_url,
                StoredEnvelope {
                    encoding: "plain".into(),
                    value: session_record("plain-token"),
                },
            ),
        ],
    );
    let mut store = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert_eq!(
        store.load_session_token(kc_url).as_deref(),
        Some("kc-token")
    );
    assert_eq!(
        store.load_session_token(plain_url).as_deref(),
        Some("plain-token")
    );
    assert_eq!(kc.calls(), vec![format!("decrypt {kc_url}")]);

    store.clear_url(plain_url).unwrap();
    assert_eq!(
        kc.calls().len(),
        1,
        "plain record sign-out must not touch keychain"
    );
    store.clear_url(kc_url).unwrap();
    assert_eq!(kc.calls().last().unwrap(), &format!("delete {kc_url}"));
    assert!(!kc.contains(kc_url));
}

#[test]
fn turning_policy_off_deletes_only_keychain_items_and_rewrites_plain() {
    let dir = TempPath::new("kc-toggle-off");
    let kc = Arc::new(RecordingKeychain::default());
    let url = "https://toggle.example.test";
    let mut store = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    store.save_session_token(url, "tok").unwrap();
    store.set_keychain_encryption(true).unwrap();
    assert_eq!(kc.calls(), vec![format!("encrypt {url}")]);
    let policy = store.set_keychain_encryption(false).unwrap();
    assert_eq!(
        policy,
        SecretStoragePolicy {
            on: false,
            migrated: true
        }
    );
    assert_eq!(kc.calls().last().unwrap(), &format!("delete {url}"));
    assert!(!kc.contains(url));
    let raw = fs::read_to_string(dir.0.join(CREDENTIALS_FILE)).unwrap();
    assert!(raw.contains("\"encoding\":\"plain\""));
    let before = kc.calls().len();
    let mut reopened = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert_eq!(reopened.load_session_token(url).as_deref(), Some("tok"));
    reopened.clear_url(url).unwrap();
    assert_eq!(kc.calls().len(), before);
}

#[test]
fn legacy_keychain_record_migrates_to_plain_exactly_once_with_policy_off() {
    let dir = TempPath::new("kc-migrate");
    let kc = Arc::new(RecordingKeychain::default());
    let good = "https://good.example.test";
    let dead = "https://dead.example.test";
    let good_env = kc.seed(good, &session_record("legacy-good"));
    // A record whose keychain item is gone (locked/absent keychain).
    let dead_env = StoredEnvelope {
        encoding: "keychain".into(),
        value: account_key(dead),
    };
    write_disk(&dir.0, None, &[(good, good_env), (dead, dead_env)]);

    let store = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert_eq!(
        store.policy(),
        SecretStoragePolicy {
            on: false,
            migrated: true
        }
    );
    let mut calls = kc.calls();
    calls.sort();
    assert_eq!(
        calls,
        vec![format!("decrypt {dead}"), format!("decrypt {good}")]
    );
    assert_eq!(
        store.load_session_token(good).as_deref(),
        Some("legacy-good")
    );
    assert!(store.load_session_token(dead).is_none());
    let disk: HashMap<String, StoredEnvelope> =
        serde_json::from_slice(&fs::read(dir.0.join(CREDENTIALS_FILE)).unwrap()).unwrap();
    assert_eq!(disk[good].encoding, "plain");
    assert_eq!(
        disk[dead].encoding, "keychain",
        "undecryptable blob is kept"
    );
    let saved: SecretStoragePolicy =
        serde_json::from_slice(&fs::read(dir.0.join(POLICY_FILE)).unwrap()).unwrap();
    assert!(saved.migrated && !saved.on);

    // Later launches and sign-out of the dropped record never touch the keychain.
    let mut relaunch = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert!(relaunch.load_session_token(dead).is_none());
    relaunch.clear_url(dead).unwrap();
    relaunch.clear_url(good).unwrap();
    assert_eq!(kc.calls().len(), 2);
}

#[test]
fn test_builds_never_construct_the_real_os_keychain() {
    assert!(os_keychain_denied());
    let dir = TempPath::new("kc-default");
    let url = "https://default-store.example.test";
    let mut store = CredentialStore::open_dir(dir.0.clone());
    store.save_session_token(url, "t").unwrap();
    // Would run secret-tool / security on the host if open_dir wired OsKeychainBackend.
    store.set_keychain_encryption(true).unwrap();
    store.clear_url(url).unwrap();
    let mut eph = CredentialStore::ephemeral();
    eph.save_session_token(url, "t").unwrap();
    eph.clear_url(url).unwrap();
    assert_eq!(
        mock_keychain_calls_for(url),
        vec![format!("encrypt {url}"), format!("delete {url}")]
    );
    for op in ["encrypt", "decrypt", "delete"] {
        let hit = std::panic::catch_unwind(|| guard_os_keychain(op));
        assert!(
            hit.is_err(),
            "guard_os_keychain({op}) must panic under test"
        );
    }
}

/// Plain-text consent names only the access token (Desktop
/// hardening.ts:186-212): an OAuth grant and headers that sit only in the
/// cache (their own keychain writes failed) never ride into the plain file.
#[test]
fn consented_plain_fallback_writes_only_the_session_token() {
    let dir = TempPath::new("plain-only-token");
    let kc = Arc::new(RecordingKeychain::failing());
    let url = "https://plain-only.example.test";
    let mut store = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    store.set_keychain_encryption(true).unwrap();
    let grant = NativeTokenSet {
        access_token: "oauth-access-secret".into(),
        refresh_token: "oauth-refresh-secret".into(),
        ..Default::default()
    };
    assert!(
        store.save_oauth(url, grant).is_err(),
        "keychain write fails"
    );
    assert!(
        store
            .save_headers(url, vec![("X-Proxy".into(), "header-secret".into())])
            .is_err()
    );
    assert_eq!(
        store.save_session_token_checked(url, "consented-token", false),
        Err(TokenSaveError::SecureStorageUnavailable)
    );
    assert_eq!(
        store.save_session_token_checked(url, "consented-token", true),
        Ok(TokenStorage::PlainFallback)
    );
    let raw = fs::read_to_string(dir.0.join(CREDENTIALS_FILE)).unwrap();
    assert!(
        raw.contains("consented-token"),
        "the consented token is stored"
    );
    for secret in [
        "oauth-access-secret",
        "oauth-refresh-secret",
        "header-secret",
        "X-Proxy",
    ] {
        assert!(!raw.contains(secret), "{secret} must not be written plain");
    }
    let reloaded = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert_eq!(
        reloaded.load_session_token(url).as_deref(),
        Some("consented-token")
    );
    assert!(reloaded.load_oauth(url).is_none());
    assert!(reloaded.load_headers(url).is_empty());
}

/// A snapshot restore after a failed save puts the previous token (or
/// none) back, and with the policy off it never calls the keychain.
#[test]
fn restore_after_failed_save_puts_previous_token_back_policy_off() {
    let dir = TempPath::new("restore-off");
    let kc = Arc::new(RecordingKeychain::default());
    let url = "https://restore-off.example.test";
    let fresh = "https://restore-off-new.example.test";
    let mut store = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    store.save_session_token(url, "old-token").unwrap();
    let snap = store.snapshot(url);
    store
        .save_session_token_checked(url, "new-token", false)
        .unwrap();
    store.restore(snap, false).unwrap();
    assert_eq!(store.load_session_token(url).as_deref(), Some("old-token"));
    assert_eq!(
        CredentialStore::with_keychain(dir.0.clone(), kc.clone())
            .load_session_token(url)
            .as_deref(),
        Some("old-token")
    );
    let snap = store.snapshot(fresh);
    store
        .save_session_token_checked(fresh, "orphan-token", false)
        .unwrap();
    store.restore(snap, false).unwrap();
    assert!(store.load_session_token(fresh).is_none());
    let raw = fs::read_to_string(dir.0.join(CREDENTIALS_FILE)).unwrap();
    assert!(!raw.contains("orphan-token") && !raw.contains("new-token"));
    assert!(
        kc.calls().is_empty(),
        "policy off: zero keychain calls, got {:?}",
        kc.calls()
    );
}

/// Policy on: the failed save had overwritten the keychain item, so the
/// restore rewrites the previous secret, or deletes a new orphan item.
#[test]
fn restore_after_failed_save_rewrites_previous_keychain_secret() {
    let dir = TempPath::new("restore-on");
    let kc = Arc::new(RecordingKeychain::default());
    let url = "https://restore-on.example.test";
    let fresh = "https://restore-on-new.example.test";
    let mut store = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    store.set_keychain_encryption(true).unwrap();
    store.save_session_token(url, "old-kc-token").unwrap();
    let snap = store.snapshot(url);
    assert_eq!(
        store.save_session_token_checked(url, "new-kc-token", false),
        Ok(TokenStorage::Keychain)
    );
    store.restore(snap, true).unwrap();
    assert_eq!(
        CredentialStore::with_keychain(dir.0.clone(), kc.clone())
            .load_session_token(url)
            .as_deref(),
        Some("old-kc-token")
    );
    let snap = store.snapshot(fresh);
    store
        .save_session_token_checked(fresh, "orphan-kc", false)
        .unwrap();
    assert!(kc.contains(fresh));
    store.restore(snap, true).unwrap();
    assert!(!kc.contains(fresh), "no orphaned keychain item");
    assert!(
        CredentialStore::with_keychain(dir.0.clone(), kc.clone())
            .load_session_token(fresh)
            .is_none()
    );
}

fn grant(access: &str) -> NativeTokenSet {
    NativeTokenSet {
        access_token: access.into(),
        refresh_token: format!("{access}-refresh"),
        ..Default::default()
    }
}

#[cfg(unix)]
fn set_dir_writable(dir: &Path, writable: bool) {
    use std::os::unix::fs::PermissionsExt;
    let mode = if writable { 0o700 } else { 0o500 };
    fs::set_permissions(dir, fs::Permissions::from_mode(mode)).unwrap();
}

/// Policy on, the keychain works, but credentials.json cannot be
/// rewritten: the OAuth (and token) save fails after it overwrote the
/// keychain item, and the restore puts the PREVIOUS secret back in that
/// item. Envelope file and cache are unchanged.
#[cfg(unix)]
#[test]
fn failed_persist_after_keychain_write_restores_previous_keychain_secret() {
    let dir = TempPath::new("persist-after-kc");
    let kc = Arc::new(RecordingKeychain::default());
    let url = "https://persist-after-kc.example.test";
    let mut store = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    store.set_keychain_encryption(true).unwrap();
    store.save_session_token(url, "old-kc-token").unwrap();
    let disk_before = fs::read(dir.0.join(CREDENTIALS_FILE)).unwrap();

    // OAuth grant.
    let snap = store.snapshot(url);
    set_dir_writable(&dir.0, false);
    let f = store
        .save_oauth_checked(url, grant("new-grant"))
        .unwrap_err();
    assert!(f.keychain_written, "the keychain item was written first");
    let reload = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert_eq!(
        reload.load_oauth(url).map(|g| g.access_token).as_deref(),
        Some("new-grant"),
        "precondition: the keychain item the old envelope points to holds the new grant"
    );
    let _ = store.restore(snap, f.keychain_written);
    set_dir_writable(&dir.0, true);
    assert_eq!(
        fs::read(dir.0.join(CREDENTIALS_FILE)).unwrap(),
        disk_before,
        "envelope unchanged"
    );
    assert!(store.load_oauth(url).is_none(), "cache unchanged");
    assert_eq!(
        store.load_session_token(url).as_deref(),
        Some("old-kc-token")
    );
    let reload = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert!(
        reload.load_oauth(url).is_none(),
        "keychain item no longer holds the grant"
    );
    assert_eq!(
        reload.load_session_token(url).as_deref(),
        Some("old-kc-token")
    );

    // Typed token: same shape, reported as PersistAfterKeychain.
    let snap = store.snapshot(url);
    set_dir_writable(&dir.0, false);
    let e = store
        .save_session_token_checked(url, "new-kc-token", false)
        .unwrap_err();
    assert!(
        matches!(e, TokenSaveError::PersistAfterKeychain(_)),
        "{e:?}"
    );
    let _ = store.restore(snap, true);
    set_dir_writable(&dir.0, true);
    assert_eq!(fs::read(dir.0.join(CREDENTIALS_FILE)).unwrap(), disk_before);
    assert_eq!(
        store.load_session_token(url).as_deref(),
        Some("old-kc-token")
    );
    let reload = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert_eq!(
        reload.load_session_token(url).as_deref(),
        Some("old-kc-token")
    );
}

/// Policy on and the encrypt itself fails: nothing was written, so the
/// restore makes no keychain call (no re-encrypt, no delete) and the
/// previous keychain-backed credentials stay intact.
#[test]
fn failed_encrypt_restore_keeps_previous_credentials_without_keychain_calls() {
    let dir = TempPath::new("encrypt-fails");
    let kc = Arc::new(RecordingKeychain::failing());
    let url = "https://encrypt-fails.example.test";
    let base = normalize_base_url(url);
    let env = kc.seed(&base, &session_record("prev-token"));
    write_disk(
        &dir.0,
        Some(SecretStoragePolicy {
            on: true,
            migrated: true,
        }),
        &[(base.as_str(), env)],
    );
    let disk_before = fs::read(dir.0.join(CREDENTIALS_FILE)).unwrap();
    let mut store = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert_eq!(store.load_session_token(url).as_deref(), Some("prev-token"));
    let snap = store.snapshot(url);
    let before = kc.calls().len();
    let f = store
        .save_oauth_checked(url, grant("never-stored"))
        .unwrap_err();
    assert!(!f.keychain_written);
    store.restore(snap, f.keychain_written).unwrap();
    assert_eq!(
        kc.calls()[before..].to_vec(),
        vec![format!("encrypt {base}")],
        "one failed encrypt, then no re-encrypt or delete"
    );
    assert!(kc.contains(&base), "previous keychain item kept");
    assert_eq!(fs::read(dir.0.join(CREDENTIALS_FILE)).unwrap(), disk_before);
    assert!(store.load_oauth(url).is_none());
    assert_eq!(store.load_session_token(url).as_deref(), Some("prev-token"));
    let reload = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert_eq!(
        reload.load_session_token(url).as_deref(),
        Some("prev-token")
    );
}

#[test]
fn unconfigured_keychain_fails_closed() {
    let kc = super::crypto::UnconfiguredKeychain;
    assert!(kc.encrypt("https://example.test", "secret").is_err());
    assert!(
        kc.decrypt(
            "https://example.test",
            &StoredEnvelope {
                encoding: "keychain".into(),
                value: "k".into(),
            },
        )
        .is_err()
    );
    assert_eq!(
        kc.decrypt(
            "https://example.test",
            &StoredEnvelope {
                encoding: "plain".into(),
                value: "plain-ok".into(),
            },
        )
        .unwrap(),
        "plain-ok"
    );
    kc.delete("https://example.test");
}

#[test]
fn remote_oauth_connection_roundtrips_with_keychain_and_is_safe_when_denied() {
    const TEST_URL: &str = "https://gateway.example.test";
    assert!(os_keychain_denied());

    let dir = TempPath::new("remote-oauth");
    let kc = Arc::new(RecordingKeychain::default());
    let mut store = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    store.set_keychain_encryption(true).unwrap();
    let tokens = NativeTokenSet {
        access_token: "remote-access-tok".into(),
        refresh_token: "remote-refresh-tok".into(),
        expires_at: 2_000_000_000,
        provider: "nous".into(),
        ..Default::default()
    };
    store.save_oauth(TEST_URL, tokens.clone()).unwrap();
    store.set_active("remote-gw", TEST_URL, true).unwrap();

    let raw = fs::read_to_string(dir.0.join(CREDENTIALS_FILE)).unwrap();
    assert!(raw.contains("\"keychain\""));
    assert!(!raw.contains("remote-access-tok"));
    assert!(!raw.contains("remote-refresh-tok"));

    let mut reloaded = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    let conn = reloaded.load_connection(TEST_URL, true).unwrap();
    assert_eq!(conn.url, TEST_URL);
    assert_eq!(conn.token, "remote-access-tok");
    assert!(conn.oauth);
    assert_eq!(conn.profile, "default");
    assert_eq!(
        reloaded.restore_active_connection().unwrap().0.id,
        "remote-gw"
    );

    // Reopening via open_dir while os_keychain_denied() gets a fresh inert
    // RecordingKeychain and never touches the OS keychain; decrypt fails safely.
    let denied = CredentialStore::open_dir(dir.0.clone());
    assert!(denied.load_connection(TEST_URL, true).is_none());

    reloaded.clear_oauth(TEST_URL).unwrap();
    assert!(!kc.contains(TEST_URL));

    // A failing/locked keychain rejects the OAuth write without leaking to disk.
    let fail_dir = TempPath::new("remote-oauth-fail");
    let fail_kc = Arc::new(RecordingKeychain::failing());
    let mut failing = CredentialStore::with_keychain(fail_dir.0.clone(), fail_kc.clone());
    failing.set_keychain_encryption(true).unwrap();
    let fail_err = failing.save_oauth_checked(TEST_URL, tokens).unwrap_err();
    assert!(!fail_err.keychain_written);
    let fail_raw = fs::read_to_string(fail_dir.0.join(CREDENTIALS_FILE)).unwrap();
    assert_eq!(fail_raw, "{}");
    assert!(
        CredentialStore::with_keychain(fail_dir.0.clone(), fail_kc)
            .load_connection(TEST_URL, true)
            .is_none()
    );

    clear_runtime_record(TEST_URL);
}

#[test]
fn corrupt_credentials_are_preserved_without_wiping() {
    let (dir, u) = (TempPath::new("corrupt"), "https://c.example.test");
    let kc = Arc::new(RecordingKeychain::default());
    let c = dir.0.join(CREDENTIALS_FILE);
    let mut s = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert!(s.set_keychain_encryption(true).is_ok() && s.save_oauth(u, grant("old")).is_ok());
    let snap = s.snapshot(u);
    assert!(s.save_session_token(u, "mid").is_ok() && fs::write(&c, b"{corrupt").is_ok());
    assert!(s.clear_oauth(u).is_err() && fs::read(&c).unwrap() == b"{corrupt");
    for raw in [b"{corrupt".as_slice(), b"", b"[]"] {
        let n = kc.calls().len();
        assert!(fs::write(&c, raw).is_ok() && s.save_session_token(u, "x").is_err());
        let o = s.save_oauth_checked(u, grant("n")).unwrap_err();
        let h = s.save_headers_checked(u, vec![]).unwrap_err();
        assert!(!o.keychain_written && !h.keychain_written && s.save_headers(u, vec![]).is_err());
        assert!(s.save_session_token_checked(u, "x", true).is_err() && s.clear_url(u).is_err());
        assert!(s.set_keychain_encryption(false).is_err() && s.policy().on);
        assert!(kc.calls().len() == n && fs::read(&c).unwrap() == raw);
    }
    assert!(s.restore(snap, true).is_err() && fs::read(&c).unwrap() == b"[]");
    assert_eq!(kc.calls().last().unwrap(), &format!("encrypt {u}"));
    clear_runtime_record(u);
}
