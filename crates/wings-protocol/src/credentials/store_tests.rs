use super::super::TempPath;
use super::*;
use std::fs;

fn tok(access: &str, refresh: &str) -> NativeTokenSet {
    NativeTokenSet {
        access_token: access.into(),
        refresh_token: refresh.into(),
        ..Default::default()
    }
}

#[test]
fn rejects_empty_or_whitespace_tokens_and_filters_on_load() {
    let dir = TempPath::new("cred-val");
    let kc = Arc::new(RecordingKeychain::default());
    let mut s = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    let url = "https://val.example.test";
    for bad in ["", " ", "   \t", "tok with space", "tok\r\n", " tok "] {
        assert!(s.save_session_token(url, bad).is_err());
        let r = s.save_session_token_checked(url, bad, true);
        assert!(matches!(r, Err(TokenSaveError::Other(_))));
        assert!(
            !s.save_oauth_checked(url, tok(bad, ""))
                .unwrap_err()
                .keychain_written
        );
        if !bad.is_empty() {
            assert!(s.save_oauth_checked(url, tok("acc-ok", bad)).is_err());
        }
    }
    assert!(s.load_session_token(url).is_none() && s.load_oauth(url).is_none());
    assert!(kc.calls().is_empty());
    let bad_rec = StoredRecord {
        session_token: Some("   ".into()),
        oauth: Some(tok("\t\n", "")),
        ..Default::default()
    };
    s.cache.insert(url.into(), bad_rec);
    assert!(s.load_connection(url, false).is_none() && s.load_connection(url, true).is_none());
}

#[test]
fn failed_saves_do_not_poison_in_memory_cache() {
    let dir = TempPath::new("cred-poison");
    let kc = Arc::new(RecordingKeychain::failing());
    let mut s = CredentialStore::with_keychain(dir.0.clone(), kc);
    s.set_keychain_encryption(true).unwrap();
    let url = "https://poison.example.test";
    assert!(
        s.save_oauth_checked(url, tok("acc-fail", "ref-fail"))
            .is_err()
    );
    assert!(s.save_session_token(url, "sess-fail").is_err());
    assert!(
        s.save_headers(url, vec![("X-Test".into(), "1".into())])
            .is_err()
    );
    assert!(s.load_oauth(url).is_none() && s.load_session_token(url).is_none());
    assert!(s.load_headers(url).is_empty());
}

#[test]
fn unreadable_policy_refuses_saves_and_failed_set_active_keeps_prior() {
    let dir = TempPath::new("cred-pol");
    fs::create_dir_all(&dir.0).unwrap();
    fs::write(dir.0.join(POLICY_FILE), b"{corrupt").unwrap();
    let kc = Arc::new(RecordingKeychain::default());
    let mut s = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    let url = "https://pol.example.test";
    assert!(s.save_session_token(url, "tok").is_err());
    let r = s.save_session_token_checked(url, "tok", true);
    assert!(matches!(r, Err(TokenSaveError::Other(_))));
    assert!(
        !s.save_oauth_checked(url, tok("acc", ""))
            .unwrap_err()
            .keychain_written
    );
    let h = s.save_headers_checked(url, vec![]).unwrap_err();
    assert!(!h.keychain_written && s.save_headers(url, vec![]).is_err());
    assert!(!dir.0.join(CREDENTIALS_FILE).exists() && kc.calls().is_empty());
    assert!(s.set_keychain_encryption(true).is_ok() && s.save_session_token(url, "tok").is_ok());
    s.set_active("ok", url, false).unwrap();
    fs::remove_file(dir.0.join(ACTIVE_SESSION_FILE)).unwrap();
    fs::create_dir(dir.0.join(ACTIVE_SESSION_FILE)).unwrap();
    assert!(s.set_active("bad", url, true).is_err() && s.load_active().unwrap().id == "ok");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let md = TempPath::new("cred-mig");
        fs::create_dir_all(&md.0).unwrap();
        let mkc = Arc::new(RecordingKeychain::default());
        let env = mkc.seed(url, r#"{"sessionToken":"legacy"}"#);
        let raw = serde_json::to_vec(&HashMap::from([(url, env)])).unwrap();
        fs::write(md.0.join(CREDENTIALS_FILE), raw).unwrap();
        fs::set_permissions(&md.0, fs::Permissions::from_mode(0o500)).unwrap();
        let ms = CredentialStore::with_keychain(md.0.clone(), mkc);
        fs::set_permissions(&md.0, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!ms.policy().migrated && !md.0.join(POLICY_FILE).exists());
    }
}

#[cfg(unix)]
#[test]
fn creates_credential_dir_with_0700_mode() {
    use std::os::unix::fs::PermissionsExt;
    let root = TempPath::new("cred-mode");
    let dir = root.0.join("nested");
    let mut store =
        CredentialStore::with_keychain(dir.clone(), Arc::new(RecordingKeychain::default()));
    store
        .save_session_token("https://mode.example.test", "tok-mode")
        .unwrap();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(&dir), mode(&root.0)), (0o700, 0o700));
    assert_eq!(mode(&dir.join(CREDENTIALS_FILE)), 0o600);
}
