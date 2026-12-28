use std::sync::Arc;
use wings_platform::keychain::OsKeychainBackend;
use wings_protocol::credentials::{
    CredentialStore, CryptoBackend, RecordingKeychain, StoredEnvelope, deny_os_keychain,
    mock_keychain_calls_for, os_keychain_denied, set_default_keychain,
};

#[test]
fn deny_guard_blocks_non_test_crate_and_double_registration_fails_cleanly() {
    deny_os_keychain();
    assert!(os_keychain_denied());

    // First registration succeeds; double-registration returns Err without panicking.
    assert!(set_default_keychain(Arc::new(RecordingKeychain::default())).is_ok());
    assert!(set_default_keychain(Arc::new(OsKeychainBackend)).is_err());

    // With `deny_os_keychain()` active, even `wings-platform` compiled without `cfg!(test)`
    // panics via `guard_os_keychain` instead of touching the host keychain.
    for op in ["encrypt", "decrypt", "delete"] {
        let hit = std::panic::catch_unwind(|| match op {
            "encrypt" => {
                let _ = OsKeychainBackend.encrypt("x", "y");
            }
            "decrypt" => {
                let _ = OsKeychainBackend.decrypt(
                    "x",
                    &StoredEnvelope {
                        encoding: "keychain".into(),
                        value: "k".into(),
                    },
                );
            }
            _ => OsKeychainBackend.delete("x"),
        });
        assert!(
            hit.is_err(),
            "OsKeychainBackend::{op} must panic after deny_os_keychain()"
        );
    }

    // Default stores still receive the inert RecordingKeychain when denied.
    let dir = std::env::temp_dir().join(format!("wings-kc-int-{}", uuid::Uuid::new_v4()));
    let url = "https://integration-guard.example.test";
    let mut store = CredentialStore::open_dir(dir.clone());
    store.save_session_token(url, "tok").unwrap();
    store.set_keychain_encryption(true).unwrap();
    store.clear_url(url).unwrap();
    assert_eq!(
        mock_keychain_calls_for(url),
        vec![format!("encrypt {url}"), format!("delete {url}")]
    );
    let _ = std::fs::remove_dir_all(dir);
}
