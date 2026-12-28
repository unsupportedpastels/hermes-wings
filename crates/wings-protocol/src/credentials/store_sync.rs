//! Revision and digest tracking so [`super::CredentialStore`] reloads only when
//! its backing directory or keychain changed since its last sync.

use super::{
    CREDENTIALS_FILE, NativeTokenSet, POLICY_FILE, SaveFailure, SecretStoragePolicy,
    StoredEnvelope, is_valid_token,
    store_io::{
        MAX_CRED_FILE_BYTES, MAX_POLICY_FILE_BYTES, atomic_write_0600, read_regular_optional,
    },
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(super) enum FileDigest {
    #[default]
    Missing,
    Present([u8; 32]),
    Unreadable,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(super) struct SyncStamp {
    pub(super) rev: u64,
    pub(super) policy: FileDigest,
    pub(super) credentials: FileDigest,
}

pub(super) fn dir_rev(dir: &Path, bump: bool) -> u64 {
    static REVS: OnceLock<Mutex<HashMap<PathBuf, u64>>> = OnceLock::new();
    let mut revs = REVS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let key = dir.components().as_path().to_path_buf();
    if bump {
        let entry = revs.entry(key).or_insert(0);
        *entry = entry.wrapping_add(1);
        *entry
    } else {
        revs.get(&key).copied().unwrap_or(0)
    }
}

pub(super) fn digest_of(raw: &[u8]) -> [u8; 32] {
    Sha256::digest(raw).into()
}

pub(super) fn parse_envelopes(raw: &[u8]) -> Result<HashMap<String, StoredEnvelope>, String> {
    serde_json::from_slice(raw).map_err(|_| "Could not parse credential file.".to_owned())
}

pub(super) fn read_credentials_raw(
    dir: &Path,
) -> Result<(HashMap<String, StoredEnvelope>, FileDigest), String> {
    match read_regular_optional(dir, CREDENTIALS_FILE, MAX_CRED_FILE_BYTES)
        .map_err(|_| "Could not read credential file.".to_owned())?
    {
        Some(raw) => Ok((parse_envelopes(&raw)?, FileDigest::Present(digest_of(&raw)))),
        None => Ok((HashMap::new(), FileDigest::Missing)),
    }
}

pub(super) fn read_policy_state(dir: &Path) -> (Option<SecretStoragePolicy>, FileDigest) {
    match read_regular_optional(dir, POLICY_FILE, MAX_POLICY_FILE_BYTES) {
        Ok(None) => (Some(SecretStoragePolicy::default()), FileDigest::Missing),
        Ok(Some(raw)) => match serde_json::from_slice(&raw) {
            Ok(policy) => (Some(policy), FileDigest::Present(digest_of(&raw))),
            Err(_) => (None, FileDigest::Unreadable),
        },
        Err(_) => (None, FileDigest::Unreadable),
    }
}

/// The records under `dir` whose secret is in the keychain, when that is where secrets go.
pub(in crate::credentials) fn keychain_records(dir: &Path) -> Vec<(String, StoredEnvelope)> {
    if read_policy_state(dir).0.is_none_or(|policy| !policy.on) {
        return Vec::new();
    }
    let all = read_credentials_raw(dir).map_or_else(|_| HashMap::new(), |(all, _)| all);
    let kept = all.into_iter().filter(|(_, e)| e.encoding == "keychain");
    kept.collect()
}

pub(super) fn write_synced_json<T: serde::Serialize>(
    dir: Option<&Path>,
    name: &str,
    value: &T,
    encode_err: &str,
) -> Result<FileDigest, String> {
    let Some(dir) = dir else {
        return Ok(FileDigest::Missing);
    };
    let bytes = serde_json::to_vec(value).map_err(|_| encode_err.to_owned())?;
    atomic_write_0600(&dir.join(name), &bytes)?;
    dir_rev(dir, true);
    Ok(FileDigest::Present(digest_of(&bytes)))
}

pub(super) fn validate_oauth_tokens(tokens: &NativeTokenSet) -> Result<(), SaveFailure> {
    if !is_valid_token(&tokens.access_token)
        || (!tokens.refresh_token.is_empty() && !is_valid_token(&tokens.refresh_token))
    {
        return Err(SaveFailure::plain(
            "Token must not be empty or contain whitespace.".into(),
        ));
    }
    Ok(())
}
