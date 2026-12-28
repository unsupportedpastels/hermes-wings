//! Secret-storage encryption policy read/write helpers for
//! [`super::try_handle`] and [`super::super::handle_bridge_call`].
//!
//! Matches Hermes Desktop's `global.d.ts` and `electron/main.ts` contract:
//! - `getSecretStorageEncryption() -> { on: boolean }` (never touches the keychain)
//! - `setSecretStorageEncryption(on: boolean) -> { on: boolean }` on success,
//!   or `{ ok: false, error: string }` on validation/guard/keychain failure.

use super::super::bridge_ops_logs::{is_real_dir, open_regular_readonly};
use crate::runtime::{open_credential_store, sanitize_error_message};
use serde_json::{Value, json};
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use wings_platform::app_log;
use wings_protocol::credentials::{CredentialStore, POLICY_FILE};

type Rx = async_channel::Receiver<Value>;

pub(super) const MAX_POLICY_BYTES: u64 = 4096;
const MAX_SECRET_OPS: usize = 4;
static ACTIVE_SECRET_OPS: AtomicUsize = AtomicUsize::new(0);

struct SecretOpSlot;

impl SecretOpSlot {
    fn try_acquire() -> Option<Self> {
        let bump = |n| (n < MAX_SECRET_OPS).then_some(n + 1);
        ACTIVE_SECRET_OPS
            .try_update(Ordering::AcqRel, Ordering::Acquire, bump)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for SecretOpSlot {
    fn drop(&mut self) {
        ACTIVE_SECRET_OPS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn err(msg: &str) -> Value {
    json!({ "ok": false, "error": msg })
}

fn resolve_policy_dir(store_dir: Option<&Path>) -> Option<PathBuf> {
    store_dir
        .map(Path::to_path_buf)
        .or_else(app_log::config_dir)
}

fn dir_ok_or_missing(dir: &Path) -> bool {
    let normalized = dir.components().as_path();
    normalized.is_absolute()
        && match fs::symlink_metadata(normalized) {
            Ok(meta) => meta.file_type().is_dir(),
            Err(io_err) => io_err.kind() == ErrorKind::NotFound,
        }
}

/// Reads the persisted secret-storage encryption policy, returning `false`
/// whenever OS integration/keychain access is denied or the policy is missing/invalid.
pub(super) fn read_secret_storage_encryption(store_dir: Option<&Path>) -> bool {
    read_secret_storage_encryption_with_denied(store_dir, super::oauth_denied())
}

/// Same as [`read_secret_storage_encryption`] with an explicit denial flag for tests.
pub(super) fn read_secret_storage_encryption_with_denied(
    store_dir: Option<&Path>,
    denied: bool,
) -> bool {
    if denied {
        return false;
    }
    resolve_policy_dir(store_dir)
        .as_deref()
        .is_some_and(read_secret_storage_encryption_in)
}

/// Keychain availability exposed as `secureTokenStorage`, matching Desktop's
/// `probeSecureTokenStorage()` (`electron/main.ts:7449-7459`):
/// - Keeps `false` whenever `denied` (`os_keychain_denied()`) is active.
/// - Returns `true` without probing the OS keychain while encryption is opted
///   out (`policy.on == false`, the default) so plain-text opt-in warnings do
///   not fire (`profile-remote-override-dialog.tsx:136`).
/// - When encryption is enabled, returns `encryption_available()`.
pub(super) fn probe_secure_token_storage_with(
    store_dir: Option<&Path>,
    denied: bool,
    encryption_available: impl FnOnce() -> bool,
) -> bool {
    if denied {
        return false;
    }
    if !read_secret_storage_encryption_with_denied(store_dir, false) {
        return true;
    }
    encryption_available()
}

/// Production `secureTokenStorage` probe using the platform's keychain support
/// (only consulted when `policy.on` is `true` and `denied` is `false`).
pub(in crate::upstream::bridge_ops) fn probe_secure_token_storage(
    store_dir: Option<&Path>,
    denied: bool,
) -> bool {
    probe_secure_token_storage_with(store_dir, denied, || {
        cfg!(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows"
        ))
    })
}

/// Strictly reads `<dir>/secure-token-storage.json` without following symlinks.
pub(super) fn read_secret_storage_encryption_in(dir: &Path) -> bool {
    let open = || open_regular_readonly(&dir.join(POLICY_FILE)).ok();
    let Some((file, len)) = is_real_dir(dir).then(open).flatten() else {
        return false;
    };
    let mut raw = Vec::new();
    let ok = len <= MAX_POLICY_BYTES
        && file
            .take(MAX_POLICY_BYTES + 1)
            .read_to_end(&mut raw)
            .is_ok();
    if !ok || raw.len() as u64 > MAX_POLICY_BYTES {
        return false;
    }
    let val = serde_json::from_slice::<Value>(&raw).ok();
    val.and_then(|v| v.as_object()?.get("on")?.as_bool()) == Some(true)
}

/// Handles `window.hermesDesktop.setSecretStorageEncryption(on)`.
///
/// Refuses without touching the OS keychain or disk when `oauth_denied()` is true;
/// otherwise delegates to [`CredentialStore::set_keychain_encryption`].
pub(super) fn handle_set_secret_storage_encryption(
    store_dir: Option<&Path>,
    args: &[Value],
) -> Value {
    apply_set_secret_storage_encryption(store_dir, args, super::oauth_denied(), |dir| {
        open_credential_store(Some(dir))
    })
}

/// Spawns `window.hermesDesktop.setSecretStorageEncryption(on)` on a bounded OS
/// worker thread so callers can `.await` without occupying GPUI's UI thread or
/// `background_executor`.
pub(in crate::upstream::bridge_ops) fn spawn_set(store_dir: Option<PathBuf>, args: &[Value]) -> Rx {
    spawn_set_with(store_dir, args, super::oauth_denied(), |dir| {
        open_credential_store(Some(dir))
    })
}

pub(super) fn spawn_set_with<F>(
    store_dir: Option<PathBuf>,
    args: &[Value],
    denied: bool,
    open_store: F,
) -> Rx
where
    F: FnOnce(PathBuf) -> CredentialStore + Send + 'static,
{
    let Some(requested) = args.first().and_then(Value::as_bool) else {
        return super::ready_rx(err("Secret storage encryption flag must be a boolean."));
    };
    if denied {
        return super::ready_rx(err(
            "Secret storage encryption cannot be changed while OS keychain access is disabled.",
        ));
    }
    let Some(slot) = SecretOpSlot::try_acquire() else {
        return super::ready_rx(err(
            "Too many secret storage encryption updates are already pending.",
        ));
    };
    let (tx, rx) = async_channel::bounded(1);
    let tx_err = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("wings-secret-enc".into())
        .spawn(move || {
            let val =
                run_set_secret_storage_encryption(store_dir.as_deref(), requested, open_store);
            drop(slot);
            let _ = tx.send_blocking(val);
        });
    if spawned.is_err() {
        let _ = tx_err.try_send(err("Cannot start secret storage encryption worker."));
    }
    rx
}

pub(super) fn apply_set_secret_storage_encryption<F>(
    store_dir: Option<&Path>,
    args: &[Value],
    denied: bool,
    open_store: F,
) -> Value
where
    F: FnOnce(PathBuf) -> CredentialStore,
{
    let Some(requested) = args.first().and_then(Value::as_bool) else {
        return err("Secret storage encryption flag must be a boolean.");
    };
    if denied {
        return err(
            "Secret storage encryption cannot be changed while OS keychain access is disabled.",
        );
    }
    run_set_secret_storage_encryption(store_dir, requested, open_store)
}

fn run_set_secret_storage_encryption<F>(
    store_dir: Option<&Path>,
    requested: bool,
    open_store: F,
) -> Value
where
    F: FnOnce(PathBuf) -> CredentialStore,
{
    let Some(dir) = resolve_policy_dir(store_dir) else {
        return err("Config directory unavailable.");
    };
    let norm = dir.components().as_path();
    if !dir_ok_or_missing(norm) {
        return err("Could not initialize secure credential storage policy.");
    }
    crate::connect_card::flush_pending_persists();
    let mut store = open_store(norm.to_path_buf());
    match store.set_keychain_encryption(requested) {
        Ok(policy) => json!({ "on": policy.on }),
        Err(msg) => err(&sanitize_error_message(&msg, &[])),
    }
}
