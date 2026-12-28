//! On-disk atomic credential store, storage policy, and snapshot/restore.
//! Disk and keychain reads/writes serialize on `runtime::persist_lock`, always
//! acquired before `runtime` state; `*_unlocked` helpers assume the caller holds it.

#[path = "store_io.rs"]
mod store_io;
#[path = "store_sync.rs"]
mod store_sync;
use self::store_io::{
    MAX_CRED_FILE_BYTES, MAX_POLICY_FILE_BYTES, read_regular_optional, remove_regular_in_dir,
    restore_or_remove_in_dir,
};
pub(crate) use self::store_io::{atomic_write_0600, read_regular_in_dir};
pub(super) use self::store_sync::keychain_records;
use self::store_sync::{
    FileDigest, SyncStamp, dir_rev, parse_envelopes, read_credentials_raw, read_policy_state,
    validate_oauth_tokens, write_synced_json,
};
use super::{
    ACTIVE_SESSION_FILE, ActiveSession, CREDENTIALS_FILE, CryptoBackend, NativeTokenSet,
    POLICY_FILE, RecordSnapshot, RecordingKeychain, SecretStoragePolicy, StoredEnvelope,
    StoredRecord,
    crypto::default_keychain,
    is_valid_token, normalize_base_url,
    runtime::{
        clear_runtime_oauth, clear_runtime_record, lock_persist, runtime_session_token,
        set_runtime_session_token, sync_runtime_record,
    },
};
use crate::api::Connection;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

/// Where [`CredentialStore::save_session_token_checked`] put the token.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TokenStorage {
    /// Policy OFF: plain file, as designed.
    Plain,
    /// Policy ON: encrypted with the OS keychain.
    Keychain,
    /// Policy ON, keychain write failed, user consented to plain text.
    PlainFallback,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TokenSaveError {
    /// Policy ON and the keychain write failed; nothing was stored.
    SecureStorageUnavailable,
    Other(String),
    /// The keychain item was written, then the envelope file was not: a restore must undo it.
    PersistAfterKeychain(String),
}

/// A failed credential save. `keychain_written` is true only when the
/// keychain item for the URL was overwritten before the failure (policy on,
/// encrypt succeeded), so [`CredentialStore::restore`] knows whether the
/// keychain must be repaired. A failed encrypt leaves it false.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SaveFailure {
    pub message: String,
    pub keychain_written: bool,
}

impl SaveFailure {
    fn plain(message: String) -> Self {
        Self {
            message,
            keychain_written: false,
        }
    }
}

pub struct CredentialStore {
    dir: Option<PathBuf>,
    pub(super) policy: SecretStoragePolicy,
    policy_unreadable: bool,
    keychain: Arc<dyn CryptoBackend>,
    pub(super) cache: HashMap<String, StoredRecord>,
    active: Option<ActiveSession>,
    sync: SyncStamp,
}

impl Default for CredentialStore {
    fn default() -> Self {
        Self::open_default()
    }
}

impl CredentialStore {
    pub fn open_default() -> Self {
        let dir = (!super::os_keychain_denied())
            .then(super::default_config_dir)
            .flatten();
        Self::new_inner(dir, default_keychain())
    }

    /// A store with no backing directory: nothing is read from or written to disk,
    /// and the keychain is an inert [`RecordingKeychain`] that never touches the OS.
    /// The binary's tests use this, because this library's own `cfg(test)` guard in
    /// `open_default` is off when only the binary is compiled for tests.
    pub fn ephemeral() -> Self {
        Self::new_inner_unlocked(None, Arc::new(RecordingKeychain::default()))
    }

    pub fn open_dir(dir: PathBuf) -> Self {
        Self::new_inner(Some(dir), default_keychain())
    }

    pub fn with_keychain(dir: PathBuf, keychain: Arc<dyn CryptoBackend>) -> Self {
        Self::new_inner(Some(dir), keychain)
    }

    /// Open a store while the caller already holds `runtime::persist_lock`.
    pub(super) fn with_keychain_unlocked(dir: PathBuf, keychain: Arc<dyn CryptoBackend>) -> Self {
        Self::new_inner_unlocked(Some(dir), keychain)
    }

    fn new_inner(dir: Option<PathBuf>, keychain: Arc<dyn CryptoBackend>) -> Self {
        let _guard = lock_persist();
        Self::new_inner_unlocked(dir, keychain)
    }

    fn new_inner_unlocked(dir: Option<PathBuf>, keychain: Arc<dyn CryptoBackend>) -> Self {
        let (policy_opt, policy_digest) = dir
            .as_deref()
            .map(read_policy_state)
            .unwrap_or((Some(SecretStoragePolicy::default()), FileDigest::Missing));
        let (policy, policy_unreadable) =
            policy_opt.map_or((SecretStoragePolicy::default(), true), |p| (p, false));
        let active = dir
            .as_deref()
            .and_then(|d| read_regular_in_dir(d, ACTIVE_SESSION_FILE, MAX_POLICY_FILE_BYTES).ok())
            .and_then(|raw| serde_json::from_slice::<ActiveSession>(&raw).ok());
        let mut store = Self {
            dir,
            policy,
            policy_unreadable,
            keychain,
            cache: HashMap::new(),
            active,
            sync: SyncStamp {
                policy: policy_digest,
                ..SyncStamp::default()
            },
        };
        if !store.policy_unreadable {
            store.migrate_legacy_keychain_records_once();
        }
        store.reload_from_disk();
        store
    }

    fn require_readable_policy(&self) -> Result<(), String> {
        (!self.policy_unreadable)
            .then_some(())
            .ok_or_else(|| "Could not read secret storage policy.".to_owned())
    }

    /// Desktop's `migrateLegacyEncryptedSecretsOnce`: with encryption OFF and
    /// the pass not yet attempted, decrypt each keychain-encoded record once
    /// and rewrite it as plain. Marked `migrated` whether or not every record
    /// decrypts, so a broken keychain costs at most one prompt, never one per
    /// launch; undecryptable records stay on disk and read as absent.
    fn migrate_legacy_keychain_records_once(&mut self) {
        if self.policy.on || self.policy.migrated {
            return;
        }
        let Ok(mut envelopes) = self.read_envelopes() else {
            return;
        };
        let mut touched = false;
        for (url, env) in envelopes.iter_mut() {
            if env.encoding != "keychain" {
                continue;
            }
            if let Ok(plaintext) = self.keychain.decrypt(url, env) {
                *env = StoredEnvelope {
                    encoding: "plain".into(),
                    value: plaintext,
                };
                touched = true;
            }
        }
        if touched && self.write_envelopes(&envelopes).is_err() {
            return;
        }
        self.policy.migrated = true;
        if let Ok(policy) = self.write_policy() {
            self.sync.policy = policy;
        }
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    pub fn policy(&self) -> SecretStoragePolicy {
        self.policy
    }

    fn bump_rev(&self) {
        if let Some(dir) = &self.dir {
            dir_rev(dir, true);
        }
    }

    fn record_sync(&mut self, policy: FileDigest, credentials: FileDigest) {
        if let Some(dir) = &self.dir {
            self.sync = SyncStamp {
                rev: dir_rev(dir, false),
                policy,
                credentials,
            };
        }
    }

    fn read_envelopes(&self) -> Result<HashMap<String, StoredEnvelope>, String> {
        self.dir
            .as_deref()
            .map_or_else(|| Ok(HashMap::new()), |d| Ok(read_credentials_raw(d)?.0))
    }

    fn write_envelopes(&self, map: &HashMap<String, StoredEnvelope>) -> Result<FileDigest, String> {
        write_synced_json(
            self.dir.as_deref(),
            CREDENTIALS_FILE,
            map,
            "Could not encode credentials.",
        )
    }

    fn write_policy(&self) -> Result<FileDigest, String> {
        write_synced_json(
            self.dir.as_deref(),
            POLICY_FILE,
            &self.policy,
            "Could not encode secret storage policy.",
        )
    }

    fn populate_cache(&mut self, envelopes: HashMap<String, StoredEnvelope>) {
        let mut cache = HashMap::with_capacity(envelopes.len());
        for (url, env) in envelopes {
            let plaintext = if env.encoding != "keychain" {
                Ok(env.value)
            } else if self.policy.on {
                self.keychain.decrypt(&url, &env)
            } else {
                // Desktop's classifyStoredSecret 'drop': with encryption OFF and
                // the migration pass done, never touch the keychain again.
                Err("skipped".into())
            };
            if let Ok(text) = plaintext
                && let Ok(rec) = serde_json::from_str::<StoredRecord>(&text)
            {
                cache.insert(url, rec);
            }
        }
        self.cache = cache;
    }

    fn reload_from_disk(&mut self) {
        let Some(dir) = self.dir.as_deref() else {
            return;
        };
        self.sync.rev = dir_rev(dir, false);
        if let Ok((envelopes, credentials)) = read_credentials_raw(dir) {
            self.populate_cache(envelopes);
            self.sync.credentials = credentials;
        }
    }

    /// Refresh `self.policy` and `self.cache` when the backing store changed.
    /// Caller must hold `runtime::persist_lock`.
    fn reload_unlocked(&mut self) -> Result<(), String> {
        let Some(dir) = self.dir.as_deref() else {
            return Ok(());
        };
        let (envelopes, credentials) = read_credentials_raw(dir)?;
        let (policy_opt, policy_digest) = read_policy_state(dir);
        let stamp = SyncStamp {
            rev: dir_rev(dir, false),
            policy: policy_digest,
            credentials,
        };
        if stamp == self.sync {
            return Ok(());
        }
        if let Some(policy) = policy_opt {
            self.policy = policy;
            self.policy_unreadable = false;
            self.populate_cache(envelopes);
        } else {
            self.policy_unreadable = true;
        }
        self.sync = stamp;
        Ok(())
    }

    fn encode_record(&self, url: &str, rec: &StoredRecord) -> Result<StoredEnvelope, String> {
        let plaintext = serde_json::to_string(rec)
            .map_err(|_| "Could not serialize credentials.".to_owned())?;
        if self.policy.on {
            let env = self.keychain.encrypt(url, &plaintext)?;
            self.bump_rev();
            Ok(env)
        } else {
            Ok(StoredEnvelope {
                encoding: "plain".into(),
                value: plaintext,
            })
        }
    }

    fn persist_record(&mut self, base_url: &str, rec: Option<&StoredRecord>) -> Result<(), String> {
        let mut envelopes = self.read_envelopes()?;
        match rec {
            Some(r) => {
                self.require_readable_policy()?;
                let env = self.encode_record(base_url, r)?;
                envelopes.insert(base_url.to_owned(), env);
            }
            None => {
                // Only a record that actually lives in the keychain, under the
                // opt-in policy, is deleted from it. With the policy OFF no
                // keychain API is called, so sign-out can never raise a macOS
                // Keychain dialog.
                let in_keychain = envelopes
                    .remove(base_url)
                    .is_some_and(|env| env.encoding == "keychain");
                if in_keychain && self.policy.on {
                    self.keychain.delete(base_url);
                    self.bump_rev();
                }
            }
        }
        let cred = self.write_envelopes(&envelopes)?;
        self.record_sync(self.sync.policy, cred);
        Ok(())
    }

    fn delete_keychain_items(&self, urls: &[String]) {
        if !urls.is_empty() {
            urls.iter().for_each(|u| self.keychain.delete(u));
            self.bump_rev();
        }
    }

    pub fn set_keychain_encryption(&mut self, on: bool) -> Result<SecretStoragePolicy, String> {
        let _guard = lock_persist();
        self.reload_unlocked()?;
        let previous = self.policy;
        if previous.on == on && !self.policy_unreadable {
            return Ok(previous);
        }
        let prior_raw = match &self.dir {
            None => None,
            Some(dir) => read_regular_optional(dir, CREDENTIALS_FILE, MAX_CRED_FILE_BYTES)
                .map_err(|_| "Could not read credential file.".to_owned())?,
        };
        let mut envelopes = match prior_raw.as_deref() {
            None => HashMap::new(),
            Some(raw) => parse_envelopes(raw)?,
        };
        let in_keychain: HashSet<String> = envelopes
            .iter()
            .filter(|(_, env)| env.encoding == "keychain")
            .map(|(url, _)| url.clone())
            .collect();
        self.policy.on = on;
        self.policy.migrated = true;
        let mut urls: Vec<String> = self.cache.keys().cloned().collect();
        urls.sort();
        let mut newly_encrypted = Vec::new();
        for url in &urls {
            let Some(rec) = self.cache.get(url) else {
                continue;
            };
            match self.encode_record(url, rec) {
                Ok(env) => {
                    if on && env.encoding == "keychain" && !in_keychain.contains(url) {
                        newly_encrypted.push(url.clone());
                    }
                    envelopes.insert(url.clone(), env);
                }
                Err(e) => {
                    self.delete_keychain_items(&newly_encrypted);
                    self.policy = previous;
                    return Err(e);
                }
            }
        }
        let cred = match self.write_envelopes(&envelopes) {
            Ok(cred) => cred,
            Err(e) => {
                self.delete_keychain_items(&newly_encrypted);
                self.policy = previous;
                return Err(e);
            }
        };
        let pol = match self.write_policy() {
            Ok(pol) => pol,
            Err(e) => {
                if let Some(dir) = &self.dir {
                    restore_or_remove_in_dir(dir, CREDENTIALS_FILE, prior_raw.as_deref());
                }
                self.delete_keychain_items(&newly_encrypted);
                self.bump_rev();
                self.policy = previous;
                return Err(e);
            }
        };
        self.policy_unreadable = false;
        if !on {
            // User-initiated turn-off: remove only keychain items that were
            // decrypted into the cache and rewritten as plain.
            let stale: Vec<String> = urls
                .into_iter()
                .filter(|u| in_keychain.contains(u))
                .collect();
            self.delete_keychain_items(&stale);
        }
        self.record_sync(pol, cred);
        Ok(self.policy)
    }

    fn persist_checked(&mut self, base: String, rec: StoredRecord) -> Result<(), SaveFailure> {
        self.require_readable_policy().map_err(SaveFailure::plain)?;
        let mut envelopes = self.read_envelopes().map_err(SaveFailure::plain)?;
        let env = self
            .encode_record(&base, &rec)
            .map_err(SaveFailure::plain)?;
        envelopes.insert(base.clone(), env);
        let cred = self
            .write_envelopes(&envelopes)
            .map_err(|message| SaveFailure {
                message,
                keychain_written: self.policy.on,
            })?;
        self.record_sync(self.sync.policy, cred);
        self.cache.insert(base.clone(), rec.clone());
        sync_runtime_record(&base, &rec);
        Ok(())
    }

    pub fn save_oauth(&mut self, url: &str, tokens: NativeTokenSet) -> Result<(), String> {
        self.save_oauth_checked(url, tokens).map_err(|f| f.message)
    }

    /// [`save_oauth`](Self::save_oauth) that reports, on failure, whether the
    /// keychain item had already been written (see [`SaveFailure`]).
    pub fn save_oauth_checked(
        &mut self,
        url: &str,
        tokens: NativeTokenSet,
    ) -> Result<(), SaveFailure> {
        validate_oauth_tokens(&tokens)?;
        let _guard = lock_persist();
        self.reload_unlocked().map_err(SaveFailure::plain)?;
        self.save_oauth_checked_unlocked(url, tokens)
    }

    /// Persist `tokens` while the caller already holds `runtime::persist_lock`.
    pub(super) fn save_oauth_checked_unlocked(
        &mut self,
        url: &str,
        tokens: NativeTokenSet,
    ) -> Result<(), SaveFailure> {
        validate_oauth_tokens(&tokens)?;
        let base = normalize_base_url(url);
        let mut rec = self.cache.get(&base).cloned().unwrap_or_default();
        rec.oauth = Some(tokens);
        self.persist_checked(base, rec)
    }

    pub fn save_session_token(&mut self, url: &str, token: &str) -> Result<(), String> {
        if !is_valid_token(token) {
            return Err("Token must not be empty or contain whitespace.".into());
        }
        let _guard = lock_persist();
        self.reload_unlocked()?;
        let base = normalize_base_url(url);
        let mut rec = self.cache.get(&base).cloned().unwrap_or_default();
        rec.session_token = Some(token.to_owned());
        self.persist_record(&base, Some(&rec))?;
        self.cache.insert(base.clone(), rec.clone());
        sync_runtime_record(&base, &rec);
        Ok(())
    }

    /// Desktop's `saveConnectionConfig` token write with the plain-text opt-in.
    /// Policy OFF: plain, no keychain call. Policy ON: the keychain; when that
    /// write fails and `allow_plain` is false, nothing changes and
    /// [`TokenSaveError::SecureStorageUnavailable`] asks the UI for consent.
    /// With `allow_plain` the record is written plain instead.
    pub fn save_session_token_checked(
        &mut self,
        url: &str,
        token: &str,
        allow_plain: bool,
    ) -> Result<TokenStorage, TokenSaveError> {
        if !is_valid_token(token) {
            return Err(TokenSaveError::Other(
                "Token must not be empty or contain whitespace.".into(),
            ));
        }
        let _guard = lock_persist();
        self.reload_unlocked().map_err(TokenSaveError::Other)?;
        let base = normalize_base_url(url);
        let mut rec = self.cache.get(&base).cloned().unwrap_or_default();
        rec.session_token = Some(token.to_owned());
        let serialize = |r: &StoredRecord| {
            serde_json::to_string(r)
                .map_err(|_| TokenSaveError::Other("Could not serialize credentials.".into()))
        };
        let plaintext = serialize(&rec)?;
        self.require_readable_policy()
            .map_err(TokenSaveError::Other)?;
        let mut envelopes = self.read_envelopes().map_err(TokenSaveError::Other)?;
        let (env, storage) = if !self.policy.on {
            (
                StoredEnvelope {
                    encoding: "plain".into(),
                    value: plaintext,
                },
                TokenStorage::Plain,
            )
        } else {
            match self.keychain.encrypt(&base, &plaintext) {
                Ok(env) => {
                    self.bump_rev();
                    (env, TokenStorage::Keychain)
                }
                // The consent names only the access token (Desktop
                // hardening.ts:186-212 opts in the one secret being saved),
                // so the plain record carries the token alone. An OAuth
                // grant or headers in the cache fail closed: never written
                // plain, kept in memory for this session only.
                Err(_) if allow_plain => (
                    StoredEnvelope {
                        encoding: "plain".into(),
                        value: serialize(&StoredRecord {
                            session_token: Some(token.to_owned()),
                            ..Default::default()
                        })?,
                    },
                    TokenStorage::PlainFallback,
                ),
                Err(_) => return Err(TokenSaveError::SecureStorageUnavailable),
            }
        };
        envelopes.insert(base.clone(), env);
        let cred = self.write_envelopes(&envelopes).map_err(|e| {
            if storage == TokenStorage::Keychain {
                TokenSaveError::PersistAfterKeychain(e)
            } else {
                TokenSaveError::Other(e)
            }
        })?;
        self.record_sync(self.sync.policy, cred);
        self.cache.insert(base.clone(), rec.clone());
        sync_runtime_record(&base, &rec);
        Ok(storage)
    }

    /// The stored state for one URL (envelope on disk, cached record and the
    /// runtime session token), taken before a save so a later failure can put
    /// it back. Reads only; never calls the keychain.
    pub fn snapshot(&self, url: &str) -> RecordSnapshot {
        let _guard = lock_persist();
        let base = normalize_base_url(url);
        RecordSnapshot {
            envelope: self.read_envelopes().ok().and_then(|mut m| m.remove(&base)),
            record: self.cache.get(&base).cloned(),
            runtime_token: runtime_session_token(&base),
            base,
        }
    }

    /// Put a [`snapshot`](Self::snapshot) back after a failed save.
    /// `keychain_written` says whether the failed save wrote the keychain
    /// item for this URL (only possible with the policy on); only then is
    /// the keychain touched, to rewrite the previous secret or delete the
    /// new one. Otherwise the previous envelope is restored verbatim with no
    /// keychain call.
    pub fn restore(&mut self, snap: RecordSnapshot, keychain_written: bool) -> Result<(), String> {
        let _guard = lock_persist();
        let RecordSnapshot {
            base,
            envelope,
            record,
            runtime_token,
        } = snap;
        let envelopes = self.read_envelopes();
        let mut result = Ok(());
        let next_env = match envelope {
            Some(old) if keychain_written && self.policy.on && old.encoding == "keychain" => {
                match record.as_ref().map(serde_json::to_string) {
                    Some(Ok(plaintext)) => match self.keychain.encrypt(&base, &plaintext) {
                        Ok(env) => Some(env),
                        Err(e) => {
                            // Fail closed: the new secret must not stay.
                            self.keychain.delete(&base);
                            result = Err(e);
                            None
                        }
                    },
                    _ => {
                        self.keychain.delete(&base);
                        None
                    }
                }
            }
            Some(old) => {
                if keychain_written && self.policy.on {
                    self.keychain.delete(&base);
                }
                Some(old)
            }
            None => {
                if keychain_written && self.policy.on {
                    self.keychain.delete(&base);
                }
                None
            }
        };
        if keychain_written && self.policy.on {
            self.bump_rev();
        }
        let written = envelopes.and_then(|mut map| {
            if let Some(env) = next_env {
                map.insert(base.clone(), env);
            } else {
                map.remove(&base);
            }
            self.write_envelopes(&map).map(|_| ())
        });
        match record {
            Some(r) => {
                self.cache.insert(base.clone(), r);
            }
            None => {
                self.cache.remove(&base);
            }
        }
        set_runtime_session_token(&base, runtime_token);
        result.and(written)
    }

    pub fn save_headers(
        &mut self,
        url: &str,
        headers: Vec<(String, String)>,
    ) -> Result<(), String> {
        let _guard = lock_persist();
        self.reload_unlocked()?;
        let base = normalize_base_url(url);
        let mut rec = self.cache.get(&base).cloned().unwrap_or_default();
        rec.headers = headers;
        self.persist_record(&base, Some(&rec))?;
        self.cache.insert(base.clone(), rec.clone());
        sync_runtime_record(&base, &rec);
        Ok(())
    }

    /// [`save_headers`](Self::save_headers) with the shape of
    /// [`save_oauth_checked`](Self::save_oauth_checked): the cache changes only
    /// once the record is on disk, and a failure reports whether the keychain
    /// item had already been written.
    pub fn save_headers_checked(
        &mut self,
        url: &str,
        headers: Vec<(String, String)>,
    ) -> Result<(), SaveFailure> {
        let _guard = lock_persist();
        self.reload_unlocked().map_err(SaveFailure::plain)?;
        let base = normalize_base_url(url);
        let mut rec = self.cache.get(&base).cloned().unwrap_or_default();
        rec.headers = headers;
        self.persist_checked(base, rec)
    }

    pub fn load_oauth(&self, url: &str) -> Option<NativeTokenSet> {
        let base = normalize_base_url(url);
        self.cache.get(&base).and_then(|r| r.oauth.clone())
    }

    pub fn load_session_token(&self, url: &str) -> Option<String> {
        let base = normalize_base_url(url);
        self.cache.get(&base).and_then(|r| r.session_token.clone())
    }

    pub fn load_headers(&self, url: &str) -> Vec<(String, String)> {
        let base = normalize_base_url(url);
        self.cache
            .get(&base)
            .map(|r| r.headers.clone())
            .unwrap_or_default()
    }

    pub fn load_connection(&self, url: &str, oauth: bool) -> Option<Connection> {
        let base = normalize_base_url(url);
        let token = if oauth {
            self.load_oauth(&base)
                .map(|t| t.access_token)
                .filter(|t| is_valid_token(t))?
        } else {
            self.load_session_token(&base)
                .filter(|t| is_valid_token(t))?
        };
        Some(Connection {
            url: base,
            token,
            oauth,
            profile: "default".into(),
        })
    }

    pub fn clear_url(&mut self, url: &str) -> Result<(), String> {
        let _guard = lock_persist();
        self.reload_unlocked()?;
        let base = normalize_base_url(url);
        crate::core::forget_saved_chats(&base);
        self.cache.remove(&base);
        clear_runtime_record(&base);
        self.persist_record(&base, None)
    }

    pub fn clear_oauth(&mut self, url: &str) -> Result<(), String> {
        let _guard = lock_persist();
        self.reload_unlocked()?;
        let base = normalize_base_url(url);
        crate::core::forget_saved_chats(&base);
        if let Some(rec) = self.cache.get_mut(&base) {
            rec.oauth = None;
            if rec.session_token.is_none() && rec.headers.is_empty() {
                self.cache.remove(&base);
                clear_runtime_record(&base);
                return self.persist_record(&base, None);
            }
            let snap = rec.clone();
            clear_runtime_oauth(&base, &snap);
            return self.persist_record(&base, Some(&snap));
        }
        Ok(())
    }

    pub fn set_active(&mut self, id: &str, url: &str, oauth: bool) -> Result<(), String> {
        let _guard = lock_persist();
        let active = ActiveSession {
            id: id.to_owned(),
            url: normalize_base_url(url),
            oauth,
        };
        if let Some(dir) = &self.dir {
            let bytes = serde_json::to_vec(&active)
                .map_err(|_| "Could not encode active session.".to_owned())?;
            atomic_write_0600(&dir.join(ACTIVE_SESSION_FILE), &bytes)?;
        }
        self.active = Some(active);
        Ok(())
    }

    pub fn clear_active(&mut self) -> Result<(), String> {
        let _guard = lock_persist();
        self.active = None;
        if let Some(dir) = &self.dir {
            remove_regular_in_dir(dir, ACTIVE_SESSION_FILE);
        }
        Ok(())
    }

    pub fn load_active(&self) -> Option<ActiveSession> {
        self.active.clone()
    }

    pub fn restore_active_connection(&self) -> Option<(ActiveSession, Connection)> {
        let active = self.active.clone()?;
        let conn = self.load_connection(&active.url, active.oauth)?;
        if let Some(rec) = self.cache.get(&normalize_base_url(&active.url)) {
            sync_runtime_record(&active.url, rec);
        }
        Some((active, conn))
    }

    /// Sync all cached headers/tokens into the runtime transport registry.
    pub fn sync_runtime(&self) {
        for (url, rec) in &self.cache {
            sync_runtime_record(url, rec);
        }
    }
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod validation_tests;
