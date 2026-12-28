//! Pluggable credential encryption backend trait, test guards, and in-memory mock.
//!
//! Concrete OS keychain implementations (e.g. `wings-platform::keychain::OsKeychainBackend`)
//! live outside `wings-protocol` and register via [`set_default_keychain`] or
//! [`super::CredentialStore::with_keychain`].

use super::{StoredEnvelope, account_key};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

/// Pluggable OS keychain backend so encryption can be tested without touching the host keyring.
pub trait CryptoBackend: Send + Sync {
    fn encrypt(&self, account: &str, plaintext: &str) -> Result<StoredEnvelope, String>;
    fn decrypt(&self, account: &str, envelope: &StoredEnvelope) -> Result<String, String>;
    fn delete(&self, account: &str);
}

static OS_KEYCHAIN_DENIED: AtomicBool = AtomicBool::new(false);
static DEFAULT_KEYCHAIN: OnceLock<Arc<dyn CryptoBackend>> = OnceLock::new();

/// Forbid the real OS keychain for the rest of this process. Test builds call
/// this before constructing any store: from then on every default store gets an
/// inert [`RecordingKeychain`], and any platform backend calling
/// [`guard_os_keychain`] panics instead of touching the host keychain.
pub fn deny_os_keychain() {
    OS_KEYCHAIN_DENIED.store(true, Ordering::SeqCst);
}

pub fn os_keychain_denied() -> bool {
    cfg!(test) || OS_KEYCHAIN_DENIED.load(Ordering::SeqCst)
}

/// Panic when a real OS keychain backend is reached under test or after [`deny_os_keychain`].
pub fn guard_os_keychain(op: &str) {
    assert!(
        !os_keychain_denied(),
        "OsKeychainBackend::{op} reached under test; tests must use RecordingKeychain"
    );
}

/// Register the process-wide default [`CryptoBackend`] used by
/// [`super::CredentialStore::open_default`] and [`super::CredentialStore::open_dir`].
///
/// The composition root (`wings-app`) calls this once at startup with the platform
/// keychain backend. Returns `Err(backend)` if already registered. Ignored whenever
/// [`os_keychain_denied`] is true.
pub fn set_default_keychain(backend: Arc<dyn CryptoBackend>) -> Result<(), Arc<dyn CryptoBackend>> {
    DEFAULT_KEYCHAIN.set(backend)
}

/// Fail-closed fallback used when encryption is requested before any backend is registered.
pub(super) struct UnconfiguredKeychain;

impl CryptoBackend for UnconfiguredKeychain {
    fn encrypt(&self, _account: &str, _plaintext: &str) -> Result<StoredEnvelope, String> {
        Err("OS keychain backend is not configured.".into())
    }

    fn decrypt(&self, _account: &str, envelope: &StoredEnvelope) -> Result<String, String> {
        if envelope.encoding != "keychain" {
            return Ok(envelope.value.clone());
        }
        Err("OS keychain backend is not configured.".into())
    }

    fn delete(&self, _account: &str) {}
}

/// The keychain backend a store gets when the caller does not inject one.
pub(super) fn default_keychain() -> Arc<dyn CryptoBackend> {
    if os_keychain_denied() {
        Arc::new(RecordingKeychain::default())
    } else if let Some(backend) = DEFAULT_KEYCHAIN.get() {
        Arc::clone(backend)
    } else {
        Arc::new(UnconfiguredKeychain)
    }
}

fn mock_keychain_log() -> &'static Mutex<Vec<String>> {
    static LOG: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    LOG.get_or_init(|| Mutex::new(Vec::new()))
}

/// Every call any [`RecordingKeychain`] in this process received for
/// `account`, as `"<op> <account>"`.
pub fn mock_keychain_calls_for(account: &str) -> Vec<String> {
    let suffix = format!(" {account}");
    mock_keychain_log()
        .lock()
        .map(|log| {
            log.iter()
                .filter(|c| c.ends_with(&suffix))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// Inert in-memory keychain that records every call. Never touches the OS.
#[derive(Default)]
pub struct RecordingKeychain {
    fail_encrypt: bool,
    entries: Mutex<HashMap<String, String>>,
    calls: Mutex<Vec<String>>,
}

impl RecordingKeychain {
    /// A keychain whose writes always fail, like a locked or missing keychain.
    pub fn failing() -> Self {
        Self {
            fail_encrypt: true,
            ..Self::default()
        }
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    /// Seed an item as if an earlier build had written it to the keychain.
    pub fn seed(&self, account: &str, plaintext: &str) -> StoredEnvelope {
        let key = account_key(account);
        if let Ok(mut e) = self.entries.lock() {
            e.insert(key.clone(), B64.encode(plaintext.as_bytes()));
        }
        StoredEnvelope {
            encoding: "keychain".into(),
            value: key,
        }
    }

    pub fn contains(&self, account: &str) -> bool {
        self.entries
            .lock()
            .map(|e| e.contains_key(&account_key(account)))
            .unwrap_or(false)
    }

    fn record(&self, op: &str, account: &str) {
        let entry = format!("{op} {account}");
        if let Ok(mut c) = self.calls.lock() {
            c.push(entry.clone());
        }
        if let Ok(mut log) = mock_keychain_log().lock() {
            log.push(entry);
        }
    }
}

impl CryptoBackend for RecordingKeychain {
    fn encrypt(&self, account: &str, plaintext: &str) -> Result<StoredEnvelope, String> {
        self.record("encrypt", account);
        if self.fail_encrypt {
            return Err("OS keyring declined saving the credential.".into());
        }
        Ok(self.seed(account, plaintext))
    }

    fn decrypt(&self, account: &str, envelope: &StoredEnvelope) -> Result<String, String> {
        self.record("decrypt", account);
        if envelope.encoding != "keychain" {
            return Ok(envelope.value.clone());
        }
        let key = if envelope.value.is_empty() {
            account_key(account)
        } else {
            envelope.value.clone()
        };
        let b64 = self
            .entries
            .lock()
            .ok()
            .and_then(|e| e.get(&key).cloned())
            .ok_or_else(|| "Credential not found in OS keyring.".to_owned())?;
        let raw = B64
            .decode(b64)
            .map_err(|_| "Corrupted keyring secret.".to_owned())?;
        String::from_utf8(raw).map_err(|_| "Invalid UTF-8 in keyring secret.".into())
    }

    fn delete(&self, account: &str) {
        self.record("delete", account);
        if let Ok(mut e) = self.entries.lock() {
            e.remove(&account_key(account));
        }
    }
}
