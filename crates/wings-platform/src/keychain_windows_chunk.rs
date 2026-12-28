//! Pure, platform-independent chunked storage for Windows Credential Manager.
//!
//! Windows enforces `CRED_MAX_CREDENTIAL_BLOB_SIZE` = 2560 bytes per generic entry.
//! Payloads up to [`SINGLE_MAX`] bytes (that do not start with [`MANIFEST_PREFIX`])
//! are stored raw under `target` for backward compatibility. Larger payloads—and raw
//! payloads that begin with [`MANIFEST_PREFIX`]—are split into `target#g<gen>#part:0`
//! through `target#g<gen>#part:(k-1)` entries followed by a compact, SHA-256-verified
//! manifest blob (`WINGS_CHUNKED_V1:<gen>:<count>:<total_len>:<sha256>`) stored under
//! `target` as the atomic commit marker. Because each write uses a fresh generation,
//! an interrupted overwrite leaves the prior generation intact.

use std::ops::Range;

use sha2::{Digest, Sha256};

use super::windows_backend::{MAX_BLOB_BYTES, ZeroizingBytes, zeroize_bytes};

/// Maximum payload length stored raw in a single credential entry.
pub(super) const SINGLE_MAX: usize = 2_500;

/// Maximum byte length of each chunk entry.
pub(super) const MAX_CHUNK_BYTES: usize = 2_048;

/// Maximum number of chunks permitted for a single secret.
pub(super) const MAX_CHUNKS: usize = 32;

/// Maximum total payload size (`MAX_CHUNKS * MAX_CHUNK_BYTES` = 64 KiB).
pub(super) const MAX_TOTAL_BYTES: usize = MAX_CHUNKS * MAX_CHUNK_BYTES;

/// Prefix identifying a chunked credential manifest stored under `target`.
pub(super) const MANIFEST_PREFIX: &[u8] = b"WINGS_CHUNKED_V1:";

/// Prefix inserted between `target` and the generation number.
const GEN_PREFIX: &str = "#g";

/// Suffix inserted between the generation number and the zero-based chunk index.
const PART_SUFFIX: &str = "#part:";

/// Length of a lowercase hex-encoded SHA-256 digest.
const SHA256_HEX_LEN: usize = 64;

const _: () = {
    assert!(SINGLE_MAX < MAX_BLOB_BYTES);
    assert!(MAX_CHUNK_BYTES <= MAX_BLOB_BYTES);
    assert!(SINGLE_MAX <= MAX_TOTAL_BYTES);
    assert!(MANIFEST_PREFIX.len() + 20 + 1 + 20 + 1 + 20 + 1 + SHA256_HEX_LEN <= MAX_BLOB_BYTES);
};

/// Single-slot backend operations used by the chunked storage helpers.
pub(super) trait SlotStore {
    /// Reads the raw slot bytes, returning `Ok(None)` when the slot does not exist.
    fn read(&self, target: &str) -> Result<Option<ZeroizingBytes>, String>;
    /// Writes or overwrites a single raw slot.
    fn write(&self, target: &str, bytes: &[u8]) -> Result<(), String>;
    /// Deletes a single slot, treating a missing entry as `Ok(())`.
    fn delete(&self, target: &str) -> Result<(), String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Manifest {
    generation: u64,
    count: usize,
    total_len: usize,
    sha256: [u8; 32],
}

fn corrupt() -> String {
    "Corrupted Windows Credential Manager secret.".to_owned()
}

fn part_target(target: &str, generation: u64, index: usize) -> String {
    format!("{target}{GEN_PREFIX}{generation}{PART_SUFFIX}{index}")
}

fn next_generation(old: Option<Manifest>) -> u64 {
    match old.map_or(1, |m| m.generation.wrapping_add(1)) {
        0 => 1,
        next => next,
    }
}

fn format_manifest(generation: u64, count: usize, total_len: usize, digest: &[u8; 32]) -> Vec<u8> {
    use std::io::Write as _;
    let mut out = Vec::with_capacity(MANIFEST_PREFIX.len() + 32 + SHA256_HEX_LEN);
    out.extend_from_slice(MANIFEST_PREFIX);
    let _ = write!(out, "{generation}:{count}:{total_len}:");
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn parse_strict_u64(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if s.len() > 1 && s.starts_with('0') {
        return None;
    }
    s.parse().ok()
}

fn parse_strict_usize(s: &str) -> Option<usize> {
    usize::try_from(parse_strict_u64(s)?).ok()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

fn parse_strict_sha256(s: &str) -> Option<[u8; 32]> {
    let bytes = s.as_bytes();
    if bytes.len() != SHA256_HEX_LEN {
        return None;
    }
    let (pairs, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let mut out = [0u8; 32];
    for (slot, &[hi, lo]) in out.iter_mut().zip(pairs) {
        *slot = (hex_nibble(hi)? << 4) | hex_nibble(lo)?;
    }
    Some(out)
}

fn parse_manifest(blob: &[u8]) -> Result<Manifest, String> {
    let tail = blob.strip_prefix(MANIFEST_PREFIX).ok_or_else(corrupt)?;
    let text = std::str::from_utf8(tail).map_err(|_| corrupt())?;
    let mut fields = text.split(':');
    let (Some(gen_str), Some(count_str), Some(total_str), Some(sha_str), None) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    ) else {
        return Err(corrupt());
    };
    let generation = parse_strict_u64(gen_str).ok_or_else(corrupt)?;
    let count = parse_strict_usize(count_str).ok_or_else(corrupt)?;
    let total_len = parse_strict_usize(total_str).ok_or_else(corrupt)?;
    let sha256 = parse_strict_sha256(sha_str).ok_or_else(corrupt)?;
    if generation == 0
        || count == 0
        || count > MAX_CHUNKS
        || total_len == 0
        || total_len > MAX_TOTAL_BYTES
    {
        return Err(corrupt());
    }
    if count != total_len.div_ceil(MAX_CHUNK_BYTES) {
        return Err(corrupt());
    }
    Ok(Manifest {
        generation,
        count,
        total_len,
        sha256,
    })
}

fn read_existing_manifest(
    store: &impl SlotStore,
    target: &str,
) -> Result<Option<Manifest>, String> {
    let Some(existing) = store.read(target)? else {
        return Ok(None);
    };
    if !existing.0.starts_with(MANIFEST_PREFIX) {
        return Ok(None);
    }
    // Treat malformed manifests as absent here so callers can overwrite or delete them,
    // while propagating real backend read errors above.
    Ok(parse_manifest(&existing.0).ok())
}

fn delete_parts(store: &impl SlotStore, target: &str, generation: u64, range: Range<usize>) {
    for idx in range {
        let _ = store.delete(&part_target(target, generation, idx));
    }
}

/// Writes `bytes` under `target`, chunking across `target#g<gen>#part:N` slots when
/// needed, committing the manifest atomically, and removing stale chunks from any
/// prior generation.
pub(super) fn write_chunked(
    store: &impl SlotStore,
    target: &str,
    bytes: &[u8],
) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("Invalid keychain secret.".to_owned());
    }
    if bytes.len() > MAX_TOTAL_BYTES {
        return Err(format!(
            "Credential exceeds Windows Credential Manager limit ({MAX_TOTAL_BYTES} bytes)."
        ));
    }
    let old_manifest = read_existing_manifest(store, target)?;
    if bytes.len() <= SINGLE_MAX && !bytes.starts_with(MANIFEST_PREFIX) {
        store.write(target, bytes)?;
        if let Some(old) = old_manifest {
            delete_parts(store, target, old.generation, 0..old.count);
        }
        return Ok(());
    }

    let generation = next_generation(old_manifest);
    let count = bytes.len().div_ceil(MAX_CHUNK_BYTES);
    for (idx, chunk) in bytes.chunks(MAX_CHUNK_BYTES).enumerate() {
        let slot = part_target(target, generation, idx);
        if let Err(err) = store.write(&slot, chunk) {
            delete_parts(store, target, generation, 0..idx);
            return Err(err);
        }
    }
    let mut digest: [u8; 32] = Sha256::digest(bytes).into();
    let mut manifest = format_manifest(generation, count, bytes.len(), &digest);
    zeroize_bytes(&mut digest);
    let commit = store.write(target, &manifest);
    zeroize_bytes(&mut manifest);
    if let Err(err) = commit {
        delete_parts(store, target, generation, 0..count);
        return Err(err);
    }
    if let Some(old) = old_manifest {
        delete_parts(store, target, old.generation, 0..old.count);
    }
    Ok(())
}

/// Reads the secret stored under `target`, reassembling and verifying chunks when a
/// manifest is present or returning a legacy single-slot blob unchanged.
pub(super) fn read_chunked(
    store: &impl SlotStore,
    target: &str,
) -> Result<Option<ZeroizingBytes>, String> {
    let Some(first) = store.read(target)? else {
        return Ok(None);
    };
    if !first.0.starts_with(MANIFEST_PREFIX) {
        return Ok(Some(first));
    }
    let manifest = parse_manifest(&first.0)?;
    drop(first);

    let mut out = ZeroizingBytes(Vec::with_capacity(manifest.total_len));
    for idx in 0..manifest.count {
        let Some(part) = store.read(&part_target(target, manifest.generation, idx))? else {
            zeroize_bytes(&mut out.0);
            return Err(corrupt());
        };
        if part.0.is_empty()
            || part.0.len() > MAX_CHUNK_BYTES
            || out.0.len().saturating_add(part.0.len()) > manifest.total_len
        {
            zeroize_bytes(&mut out.0);
            return Err(corrupt());
        }
        out.0.extend_from_slice(&part.0);
    }
    if out.0.len() != manifest.total_len {
        zeroize_bytes(&mut out.0);
        return Err(corrupt());
    }
    let mut actual: [u8; 32] = Sha256::digest(&out.0).into();
    let mismatch = actual
        .iter()
        .zip(manifest.sha256)
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        != 0;
    zeroize_bytes(&mut actual);
    if mismatch {
        zeroize_bytes(&mut out.0);
        return Err(corrupt());
    }
    Ok(Some(out))
}

/// Deletes `target` and, if it holds a chunked manifest, all referenced chunk slots.
///
/// Propagates backend read errors without deleting `target` so referenced chunk slots
/// are not orphaned.
pub(super) fn delete_chunked(store: &impl SlotStore, target: &str) -> Result<(), String> {
    if let Some(manifest) = read_existing_manifest(store, target)? {
        delete_parts(store, target, manifest.generation, 0..manifest.count);
    }
    store.delete(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct MemStore {
        slots: RefCell<BTreeMap<String, Vec<u8>>>,
        fail_read: RefCell<Option<String>>,
        fail_write: RefCell<Option<String>>,
    }

    impl MemStore {
        fn keys(&self) -> Vec<String> {
            self.slots.borrow().keys().cloned().collect()
        }
        fn raw(&self, key: &str) -> Option<Vec<u8>> {
            self.slots.borrow().get(key).cloned()
        }
        fn insert(&self, key: &str, bytes: &[u8]) {
            self.slots
                .borrow_mut()
                .insert(key.to_owned(), bytes.to_vec());
        }
        fn remove(&self, key: &str) {
            self.slots.borrow_mut().remove(key);
        }
    }

    impl SlotStore for MemStore {
        fn read(&self, target: &str) -> Result<Option<ZeroizingBytes>, String> {
            if self.fail_read.borrow().as_deref() == Some(target) {
                return Err("simulated read failure".to_owned());
            }
            Ok(self.slots.borrow().get(target).cloned().map(ZeroizingBytes))
        }
        fn write(&self, target: &str, bytes: &[u8]) -> Result<(), String> {
            assert!(
                !bytes.is_empty() && bytes.len() <= MAX_BLOB_BYTES,
                "slot {target} size {} exceeds CredMan limit",
                bytes.len()
            );
            if self.fail_write.borrow().as_deref() == Some(target) {
                return Err("simulated write failure".to_owned());
            }
            self.slots
                .borrow_mut()
                .insert(target.to_owned(), bytes.to_vec());
            Ok(())
        }
        fn delete(&self, target: &str) -> Result<(), String> {
            self.slots.borrow_mut().remove(target);
            Ok(())
        }
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| b'a' + (i % 26) as u8).collect()
    }

    fn sha_hex(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    #[test]
    fn small_blob_passes_through_raw_and_legacy_2560_reads_unchanged() {
        let store = MemStore::default();
        let target = "hermes-wings:acct";
        let payload = pattern(SINGLE_MAX);
        write_chunked(&store, target, &payload).unwrap();
        assert_eq!(store.keys(), vec![target.to_owned()]);
        assert_eq!(store.raw(target).as_deref(), Some(payload.as_slice()));
        assert_eq!(read_chunked(&store, target).unwrap().unwrap().0, payload);

        // Pre-existing legacy entry between SINGLE_MAX and MAX_BLOB_BYTES reads unchanged.
        let legacy = pattern(MAX_BLOB_BYTES);
        store.insert(target, &legacy);
        assert_eq!(read_chunked(&store, target).unwrap().unwrap().0, legacy);
        assert!(
            read_chunked(&store, "hermes-wings:missing")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn large_payload_chunks_round_trips_and_prefix_collision_is_isolated() {
        let store = MemStore::default();
        let target = "hermes-wings:oauth";
        for (step, len) in [SINGLE_MAX + 1, 2_561, 4_096, 4_097, 10_000, MAX_TOTAL_BYTES]
            .into_iter()
            .enumerate()
        {
            let generation = (step as u64) + 1;
            let payload = pattern(len);
            let digest = sha_hex(&payload);
            assert_eq!(digest.len(), SHA256_HEX_LEN);
            write_chunked(&store, target, &payload).unwrap();
            let expected_chunks = len.div_ceil(MAX_CHUNK_BYTES);
            assert_eq!(
                store.raw(target).unwrap(),
                format!("WINGS_CHUNKED_V1:{generation}:{expected_chunks}:{len}:{digest}")
                    .into_bytes()
            );
            assert_eq!(store.keys().len(), expected_chunks + 1);
            assert_eq!(read_chunked(&store, target).unwrap().unwrap().0, payload);
        }

        // Small payload that happens to start with the manifest prefix round-trips safely.
        let colliding = b"WINGS_CHUNKED_V1:1:999";
        write_chunked(&store, target, colliding).unwrap();
        assert_eq!(store.keys().len(), 2);
        assert_eq!(
            read_chunked(&store, target).unwrap().unwrap().0,
            colliding.as_slice()
        );

        // Generation wraps from u64::MAX back to 1, skipping 0.
        let max_manifest = Manifest {
            generation: u64::MAX,
            count: 1,
            total_len: 10,
            sha256: [0; 32],
        };
        assert_eq!(next_generation(None), 1);
        assert_eq!(next_generation(Some(max_manifest)), 1);
    }

    #[test]
    fn overwrite_and_delete_clean_up_stale_and_all_parts() {
        let store = MemStore::default();
        let target = "hermes-wings:acct";
        let five_chunks = pattern(MAX_CHUNK_BYTES * 5);
        write_chunked(&store, target, &five_chunks).unwrap();
        assert_eq!(store.keys().len(), 6);

        // Shrink chunked -> fewer chunks moves to gen 2 and removes all gen 1 parts.
        let two_chunks = pattern(SINGLE_MAX + 10);
        write_chunked(&store, target, &two_chunks).unwrap();
        assert_eq!(
            store.keys(),
            vec![
                target.to_owned(),
                part_target(target, 2, 0),
                part_target(target, 2, 1),
            ]
        );
        assert_eq!(read_chunked(&store, target).unwrap().unwrap().0, two_chunks);

        // Shrink chunked -> small removes all remaining gen 2 parts.
        let small = b"short-token";
        write_chunked(&store, target, small).unwrap();
        assert_eq!(store.keys(), vec![target.to_owned()]);
        assert_eq!(read_chunked(&store, target).unwrap().unwrap().0, small);

        // Delete removes manifest and every chunk.
        write_chunked(&store, target, &five_chunks).unwrap();
        delete_chunked(&store, target).unwrap();
        assert!(store.keys().is_empty());
        // Deleting a missing entry is a no-op.
        delete_chunked(&store, target).unwrap();
        assert!(store.keys().is_empty());
    }

    #[test]
    fn missing_or_truncated_chunk_and_malformed_manifest_return_err() {
        let store = MemStore::default();
        let target = "hermes-wings:acct";
        let payload = pattern(5_000);
        write_chunked(&store, target, &payload).unwrap();

        // Missing chunk.
        store.remove(&part_target(target, 1, 1));
        assert!(read_chunked(&store, target).is_err());

        // Truncated chunk.
        store.insert(&part_target(target, 1, 1), b"short");
        assert!(read_chunked(&store, target).is_err());

        // Oversized chunk relative to manifest total (overwrite advances to gen 2).
        write_chunked(&store, target, &payload).unwrap();
        store.insert(&part_target(target, 2, 2), &pattern(MAX_CHUNK_BYTES));
        assert!(read_chunked(&store, target).is_err());

        // Malformed manifests.
        let zeros = "0".repeat(SHA256_HEX_LEN);
        let upper = "A".repeat(SHA256_HEX_LEN);
        let short = "0".repeat(SHA256_HEX_LEN - 1);
        let bad_hex = format!("{}g", "0".repeat(SHA256_HEX_LEN - 1));
        let mut bad_utf8_sha = b"WINGS_CHUNKED_V1:1:1:10:".to_vec();
        bad_utf8_sha.push(0xff);
        bad_utf8_sha.extend_from_slice(short.as_bytes());
        for bad in [
            b"WINGS_CHUNKED_V1:".to_vec(),
            b"WINGS_CHUNKED_V1:1:10".to_vec(),
            format!("WINGS_CHUNKED_V1:0:1:10:{zeros}").into_bytes(),
            format!("WINGS_CHUNKED_V1:01:1:10:{zeros}").into_bytes(),
            format!("WINGS_CHUNKED_V1:1:01:10:{zeros}").into_bytes(),
            format!("WINGS_CHUNKED_V1:1:1:10:{zeros}:extra").into_bytes(),
            format!("WINGS_CHUNKED_V1:1:33:67584:{zeros}").into_bytes(),
            format!("WINGS_CHUNKED_V1:1:2:10:{zeros}").into_bytes(),
            format!("WINGS_CHUNKED_V1:+1:1:10:{zeros}").into_bytes(),
            format!("WINGS_CHUNKED_V1:1:1:0:{zeros}").into_bytes(),
            format!("WINGS_CHUNKED_V1:1:1:10:{upper}").into_bytes(),
            format!("WINGS_CHUNKED_V1:1:1:10:{short}").into_bytes(),
            format!("WINGS_CHUNKED_V1:1:1:10:{bad_hex}").into_bytes(),
            bad_utf8_sha,
            b"WINGS_CHUNKED_V1:\xff:1:10:".to_vec(),
        ] {
            store.insert(target, &bad);
            assert!(read_chunked(&store, target).is_err(), "bad={bad:?}");
        }
    }

    #[test]
    fn empty_oversized_and_failed_write_are_rejected_cleanly() {
        let store = MemStore::default();
        let target = "hermes-wings:acct";
        assert_eq!(
            write_chunked(&store, target, b"").unwrap_err(),
            "Invalid keychain secret."
        );
        let err = write_chunked(&store, target, &pattern(MAX_TOTAL_BYTES + 1)).unwrap_err();
        assert!(err.contains("65536"));
        assert!(store.keys().is_empty());

        // Failed mid-write leaves no orphaned parts or manifest.
        *store.fail_write.borrow_mut() = Some(part_target(target, 1, 2));
        assert!(write_chunked(&store, target, &pattern(5_000)).is_err());
        assert!(store.keys().is_empty());

        // Failed manifest commit cleans up newly written parts.
        *store.fail_write.borrow_mut() = Some(target.to_owned());
        assert!(write_chunked(&store, target, &pattern(5_000)).is_err());
        assert!(store.keys().is_empty());
    }

    #[test]
    fn mid_write_failure_preserves_existing_secret_and_cleans_partial_chunks() {
        let store = MemStore::default();
        let target = "hermes-wings:acct";
        let old_secret = pattern(MAX_CHUNK_BYTES * 3);
        let new_secret: Vec<u8> = (0..MAX_CHUNK_BYTES * 4)
            .map(|i| b'A' + (i % 26) as u8)
            .collect();
        write_chunked(&store, target, &old_secret).unwrap();
        let expected_old_keys = vec![
            target.to_owned(),
            part_target(target, 1, 0),
            part_target(target, 1, 1),
            part_target(target, 1, 2),
        ];
        assert_eq!(store.keys(), expected_old_keys);

        // Fail while writing chunk 2 of 4 in generation 2; chunks 0..2 are removed and gen 1 stays.
        *store.fail_write.borrow_mut() = Some(part_target(target, 2, 2));
        assert_eq!(
            write_chunked(&store, target, &new_secret).unwrap_err(),
            "simulated write failure"
        );
        assert_eq!(store.keys(), expected_old_keys);
        assert_eq!(read_chunked(&store, target).unwrap().unwrap().0, old_secret);

        // Fail on manifest commit after writing all 4 chunks; all gen 2 chunks are removed.
        *store.fail_write.borrow_mut() = Some(target.to_owned());
        assert_eq!(
            write_chunked(&store, target, &new_secret).unwrap_err(),
            "simulated write failure"
        );
        assert_eq!(store.keys(), expected_old_keys);
        assert_eq!(read_chunked(&store, target).unwrap().unwrap().0, old_secret);
    }

    #[test]
    fn read_error_propagates_from_write_and_delete_without_deleting_manifest() {
        let store = MemStore::default();
        let target = "hermes-wings:acct";
        let secret = pattern(MAX_CHUNK_BYTES * 3);
        write_chunked(&store, target, &secret).unwrap();
        let expected_keys = store.keys();

        *store.fail_read.borrow_mut() = Some(target.to_owned());
        assert_eq!(
            write_chunked(&store, target, &pattern(MAX_CHUNK_BYTES * 2)).unwrap_err(),
            "simulated read failure"
        );
        assert_eq!(
            write_chunked(&store, target, b"small").unwrap_err(),
            "simulated read failure"
        );
        assert_eq!(
            delete_chunked(&store, target).unwrap_err(),
            "simulated read failure"
        );

        *store.fail_read.borrow_mut() = None;
        assert_eq!(store.keys(), expected_keys);
        assert_eq!(read_chunked(&store, target).unwrap().unwrap().0, secret);
    }

    #[test]
    fn tampered_same_length_chunk_fails_sha256_verification() {
        let store = MemStore::default();
        let target = "hermes-wings:acct";
        let secret = pattern(MAX_CHUNK_BYTES * 3);
        write_chunked(&store, target, &secret).unwrap();

        let slot = part_target(target, 1, 1);
        let mut tampered = store.raw(&slot).unwrap();
        tampered[42] ^= 0x01;
        store.insert(&slot, &tampered);
        assert_eq!(read_chunked(&store, target).err(), Some(corrupt()));
    }
}
