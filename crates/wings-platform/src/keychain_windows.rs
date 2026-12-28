//! Windows Credential Manager helpers and Win32 backend for [`super::OsKeychainBackend`].
//!
//! Generic credentials (`CRED_TYPE_GENERIC`) are stored per-user on the local machine
//! (`CRED_PERSIST_LOCAL_MACHINE`) using the collision-free target name `"{service}:{key}"`
//! and raw UTF-8 secret bytes. Windows enforces a hard `CRED_MAX_CREDENTIAL_BLOB_SIZE`
//! limit of 2560 bytes per entry; secrets above 2500 bytes (up to 64 KiB) are split across
//! indexed chunk entries via [`super::windows_chunk`], while smaller legacy entries stay raw.
//! Oversized secrets fail loudly instead of truncating silently. Pure validation, encoding,
//! zeroization, chunking, and error-mapping helpers compile on every platform under `cfg(test)`.

use zeroize::Zeroize;

/// Maximum Windows Credential Manager generic credential blob length in bytes
/// (`CRED_MAX_CREDENTIAL_BLOB_SIZE` = `5 * 512`).
pub(super) const MAX_BLOB_BYTES: usize = 5 * 512;

/// Maximum Windows Credential Manager generic target name length in UTF-16 code units
/// (`CRED_MAX_GENERIC_TARGET_NAME_LENGTH`).
const MAX_TARGET_NAME_UTF16: usize = 32_767;

/// Maximum Windows Credential Manager username length in UTF-16 code units
/// (`CRED_MAX_USERNAME_LENGTH`).
#[cfg(target_os = "windows")]
const MAX_USERNAME_UTF16: usize = 513;

/// Win32 `ERROR_NOT_FOUND` (`1168`, returned when a credential entry does not exist).
const WIN32_ERROR_NOT_FOUND: u32 = 0x0000_0490;

#[cfg(target_os = "windows")]
const _: () = {
    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{
        CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_MAX_GENERIC_TARGET_NAME_LENGTH,
        CRED_MAX_USERNAME_LENGTH,
    };
    assert!(WIN32_ERROR_NOT_FOUND == ERROR_NOT_FOUND.0);
    assert!(MAX_BLOB_BYTES == CRED_MAX_CREDENTIAL_BLOB_SIZE as usize);
    assert!(MAX_TARGET_NAME_UTF16 == CRED_MAX_GENERIC_TARGET_NAME_LENGTH as usize);
    assert!(MAX_USERNAME_UTF16 == CRED_MAX_USERNAME_LENGTH as usize);
};

fn is_valid_target_part(part: &str) -> bool {
    !part.trim().is_empty()
        && !part.contains(':')
        && !part.chars().any(|c| c == '\0' || c.is_control())
}

fn validate_target_utf16_len(utf16_len: usize) -> Result<(), String> {
    if utf16_len > MAX_TARGET_NAME_UTF16 {
        return Err(format!(
            "Keychain target name exceeds Windows limit ({MAX_TARGET_NAME_UTF16} UTF-16 units)."
        ));
    }
    Ok(())
}

/// Formats a deterministic, collision-free Windows Credential Manager target name
/// `"{service}:{key}"`.
///
/// Rejects empty or whitespace-only parts, `:` separators (preventing `(service, key)`
/// ambiguity), NUL/control characters, and targets exceeding `MAX_TARGET_NAME_UTF16`
/// UTF-16 code units.
fn format_target_name(service: &str, key: &str) -> Result<String, String> {
    if !is_valid_target_part(service) || !is_valid_target_part(key) {
        return Err("Invalid keychain service or account.".to_owned());
    }
    let utf16_len = service
        .encode_utf16()
        .count()
        .saturating_add(1)
        .saturating_add(key.encode_utf16().count());
    validate_target_utf16_len(utf16_len)?;
    Ok(format!("{service}:{key}"))
}

/// Encodes `s` as a NUL-terminated UTF-16 buffer, rejecting interior NUL characters.
fn encode_wide_nul(s: &str) -> Result<Vec<u16>, String> {
    if s.contains('\0') {
        return Err("Invalid keychain NUL character.".to_owned());
    }
    let mut wide: Vec<u16> = s.encode_utf16().collect();
    wide.push(0);
    Ok(wide)
}

/// Validates that a secret byte slice is non-empty and fits within `MAX_BLOB_BYTES`
/// without truncation.
fn validate_blob_len(bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("Invalid keychain secret.".to_owned());
    }
    if bytes.len() > MAX_BLOB_BYTES {
        return Err(format!(
            "Credential exceeds Windows Credential Manager limit ({MAX_BLOB_BYTES} bytes)."
        ));
    }
    Ok(())
}

/// Validates the raw blob length and pointer nullability returned by `CredReadW`.
fn validate_read_blob(len: u32, is_null: bool) -> Result<usize, String> {
    let len = usize::try_from(len).unwrap_or(usize::MAX);
    if is_null || len == 0 || len > MAX_BLOB_BYTES {
        return Err("Corrupted Windows Credential Manager secret.".to_owned());
    }
    Ok(len)
}

/// Returns `true` when `code` is Win32 `ERROR_NOT_FOUND`.
const fn is_not_found_win32(code: u32) -> bool {
    code == WIN32_ERROR_NOT_FOUND
}

/// Maps a failed `CredReadW` Win32 error code to a static message without secret data.
fn map_read_error(win32_code: Option<u32>) -> String {
    if win32_code.is_some_and(is_not_found_win32) {
        "Credential not found in Windows Credential Manager.".to_owned()
    } else {
        "Could not read Windows Credential Manager.".to_owned()
    }
}

/// Maps a failed `CredDeleteW` Win32 error code: `ERROR_NOT_FOUND` is treated as a
/// no-op (matching macOS and Linux), while other codes map to a generic error.
fn map_delete_error(win32_code: Option<u32>) -> Result<(), &'static str> {
    if win32_code.is_some_and(is_not_found_win32) {
        Ok(())
    } else {
        Err("Could not delete credential from Windows Credential Manager.")
    }
}

/// Overwrites `bytes` with zeroes via [`Zeroize`].
pub(super) fn zeroize_bytes(bytes: &mut [u8]) {
    bytes.zeroize();
}

/// Owned byte buffer cleared (including spare capacity) via [`Zeroize`] when dropped.
pub(super) struct ZeroizingBytes(pub(super) Vec<u8>);

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Converts a zeroizing secret buffer into UTF-8, wiping the bytes if decoding fails.
fn decode_secret_bytes(mut bytes: ZeroizingBytes) -> Result<String, String> {
    let owned = std::mem::take(&mut bytes.0);
    String::from_utf8(owned).map_err(|err| {
        let mut invalid = err.into_bytes();
        invalid.zeroize();
        "Invalid UTF-8 in Windows Credential Manager secret.".to_owned()
    })
}

/// RAII guard that wipes any validated credential blob before releasing a `CredReadW` buffer
/// via `CredFree`.
#[cfg(target_os = "windows")]
struct CredPtr(*mut windows::Win32::Security::Credentials::CREDENTIALW);

#[cfg(target_os = "windows")]
impl Drop for CredPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by a successful `CredReadW` call and is owned
            // exclusively by `CredPtr` with no remaining borrows. When `CredentialBlob` is
            // non-null and `CredentialBlobSize` is within `1..=MAX_BLOB_BYTES`, those bytes lie
            // inside that single writable block and are cleared before `CredFree` runs once.
            unsafe {
                let blob_ptr = (*self.0).CredentialBlob;
                let blob_len = (*self.0).CredentialBlobSize;
                if let Ok(len) = validate_read_blob(blob_len, blob_ptr.is_null()) {
                    std::slice::from_raw_parts_mut(blob_ptr, len).zeroize();
                }
                windows::Win32::Security::Credentials::CredFree(self.0.cast_const().cast());
            }
        }
    }
}

/// Writes or updates a single raw generic credential slot in Windows Credential Manager.
#[cfg(target_os = "windows")]
fn write_raw_slot(target: &str, user_key: &str, bytes: &[u8]) -> Result<(), String> {
    use windows::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredWriteW,
    };
    use windows::core::PWSTR;

    validate_target_utf16_len(target.encode_utf16().count())?;
    validate_blob_len(bytes)?;
    let mut target_wide = encode_wide_nul(target)?;
    let mut comment_wide = encode_wide_nul(super::KEYCHAIN_LABEL)?;
    let mut user_wide = if user_key.encode_utf16().count() < MAX_USERNAME_UTF16 {
        Some(encode_wide_nul(user_key)?)
    } else {
        None
    };
    let mut blob = ZeroizingBytes(bytes.to_vec());
    let blob_size = u32::try_from(blob.0.len()).map_err(|_| {
        format!("Credential exceeds Windows Credential Manager limit ({MAX_BLOB_BYTES} bytes).")
    })?;
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR::from_raw(target_wide.as_mut_ptr()),
        Comment: PWSTR::from_raw(comment_wide.as_mut_ptr()),
        CredentialBlobSize: blob_size,
        CredentialBlob: blob.0.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: user_wide
            .as_mut()
            .map_or_else(PWSTR::null, |buf| PWSTR::from_raw(buf.as_mut_ptr())),
        ..Default::default()
    };
    // SAFETY: `TargetName`, `Comment`, and optional `UserName` point to live NUL-terminated
    // UTF-16 `Vec<u16>` buffers, and `CredentialBlob` points to `blob_size` live bytes in
    // `blob`; all remain live and unmoved until `CredWriteW` returns.
    let result = unsafe { CredWriteW(&raw const credential, 0) };
    drop(blob);
    result.map_err(|_| "Windows Credential Manager declined saving the credential.".to_owned())
}

/// Reads a single raw generic credential slot, returning `Ok(None)` when absent.
#[cfg(target_os = "windows")]
fn read_raw_slot(target: &str) -> Result<Option<ZeroizingBytes>, String> {
    use windows::Win32::Foundation::WIN32_ERROR;
    use windows::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CREDENTIALW, CredReadW};
    use windows::core::PCWSTR;

    validate_target_utf16_len(target.encode_utf16().count())?;
    let target_wide = encode_wide_nul(target)?;
    let mut raw_cred: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: `target_wide` is a live NUL-terminated UTF-16 buffer, `None` passes the
    // required reserved flag value `0`, and `raw_cred` is a valid aligned out-pointer.
    let result = unsafe {
        CredReadW(
            PCWSTR::from_raw(target_wide.as_ptr()),
            CRED_TYPE_GENERIC,
            None,
            &raw mut raw_cred,
        )
    };
    if let Err(err) = result {
        let code = WIN32_ERROR::from_error(&err).map(|e| e.0);
        if code.is_some_and(is_not_found_win32) {
            return Ok(None);
        }
        return Err(map_read_error(code));
    }
    let guard = CredPtr(raw_cred);
    if raw_cred.is_null() {
        return Err("Corrupted Windows Credential Manager secret.".to_owned());
    }
    // SAFETY: `CredReadW` succeeded and `raw_cred` is non-null; `guard` owns the Win32
    // allocation and keeps the initialized `CREDENTIALW` alive until `drop(guard)`.
    let cred = unsafe { &*raw_cred };
    let len = validate_read_blob(cred.CredentialBlobSize, cred.CredentialBlob.is_null())?;
    // SAFETY: `cred.CredentialBlob` is non-null and `len` is validated within
    // `1..=MAX_BLOB_BYTES`, matching `cred.CredentialBlobSize` bytes owned by `guard`.
    let blob = unsafe { std::slice::from_raw_parts(cred.CredentialBlob.cast_const(), len) };
    let raw = ZeroizingBytes(blob.to_vec());
    drop(guard);
    Ok(Some(raw))
}

/// Deletes a single raw generic credential slot, treating `ERROR_NOT_FOUND` as `Ok(())`.
#[cfg(target_os = "windows")]
fn delete_raw_slot(target: &str) -> Result<(), String> {
    use windows::Win32::Foundation::WIN32_ERROR;
    use windows::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CredDeleteW};
    use windows::core::PCWSTR;

    validate_target_utf16_len(target.encode_utf16().count())?;
    let target_wide = encode_wide_nul(target)?;
    // SAFETY: `target_wide` is a live NUL-terminated UTF-16 buffer for the duration of
    // `CredDeleteW`, and `None` passes the required reserved flag value `0`.
    let result = unsafe {
        CredDeleteW(
            PCWSTR::from_raw(target_wide.as_ptr()),
            CRED_TYPE_GENERIC,
            None,
        )
    };
    match result {
        Ok(()) => Ok(()),
        Err(err) => {
            map_delete_error(WIN32_ERROR::from_error(&err).map(|e| e.0)).map_err(str::to_owned)
        }
    }
}

#[cfg(target_os = "windows")]
struct WinCredStore<'a> {
    user_key: &'a str,
}

#[cfg(target_os = "windows")]
impl super::windows_chunk::SlotStore for WinCredStore<'_> {
    fn read(&self, target: &str) -> Result<Option<ZeroizingBytes>, String> {
        read_raw_slot(target)
    }

    fn write(&self, target: &str, bytes: &[u8]) -> Result<(), String> {
        write_raw_slot(target, self.user_key, bytes)
    }

    fn delete(&self, target: &str) -> Result<(), String> {
        delete_raw_slot(target)
    }
}

/// Writes or updates a generic credential in Windows Credential Manager, chunking
/// payloads above `SINGLE_MAX` bytes transparently.
#[cfg(target_os = "windows")]
pub(super) fn write_secret(service: &str, key: &str, plaintext: &str) -> Result<(), String> {
    let target = format_target_name(service, key)?;
    let store = WinCredStore { user_key: key };
    super::windows_chunk::write_chunked(&store, &target, plaintext.as_bytes())
}

/// Reads a generic credential from Windows Credential Manager, reassembling chunked
/// secrets when a manifest is stored under `target`.
#[cfg(target_os = "windows")]
pub(super) fn read_secret(service: &str, key: &str) -> Result<String, String> {
    let target = format_target_name(service, key)?;
    let store = WinCredStore { user_key: key };
    let raw = super::windows_chunk::read_chunked(&store, &target)?
        .ok_or_else(|| map_read_error(Some(WIN32_ERROR_NOT_FOUND)))?;
    decode_secret_bytes(raw)
}

/// Deletes a generic credential (and any chunk slots) from Windows Credential Manager,
/// ignoring missing entries.
#[cfg(target_os = "windows")]
pub(super) fn delete_secret(service: &str, key: &str) {
    let Ok(target) = format_target_name(service, key) else {
        return;
    };
    let store = WinCredStore { user_key: key };
    let _ = super::windows_chunk::delete_chunked(&store, &target);
}

#[cfg(test)]
mod tests {
    use super::*;
    use wings_protocol::credentials::{KEYCHAIN_SERVICE, account_key};

    #[test]
    fn format_target_name_is_deterministic_and_round_trips_keys() {
        let key = account_key("https://example.test/gateway");
        let target = format_target_name(KEYCHAIN_SERVICE, &key).unwrap();
        assert_eq!(target, format!("hermes-wings:{key}"));
        assert_eq!(
            target.split_once(':'),
            Some((KEYCHAIN_SERVICE, key.as_str()))
        );

        let wide = encode_wide_nul(&target).unwrap();
        assert_eq!(wide.last(), Some(&0));
        let decoded = String::from_utf16(&wide[..wide.len() - 1]).unwrap();
        assert_eq!(decoded, target);
    }

    #[test]
    fn format_target_name_rejects_empty_control_nul_colon_and_oversized() {
        for bad in [
            "",
            " ",
            "\t",
            "\n",
            "a\0b",
            "a\nb",
            "a\rb",
            "a\x7fb",
            "a\u{0085}b",
            "a:b",
        ] {
            assert!(format_target_name(bad, "key").is_err(), "service={bad:?}");
            assert!(format_target_name("svc", bad).is_err(), "key={bad:?}");
        }

        // Exact UTF-16 limit (service "s" + ":" + 32765 'a' = 32767).
        let exact = "a".repeat(MAX_TARGET_NAME_UTF16 - 2);
        assert_eq!(
            format_target_name("s", &exact)
                .unwrap()
                .encode_utf16()
                .count(),
            MAX_TARGET_NAME_UTF16
        );
        let too_long = "a".repeat(MAX_TARGET_NAME_UTF16 - 1);
        assert!(format_target_name("s", &too_long).is_err());

        // Surrogate pair ('🚀' = 2 UTF-16 code units, 1 scalar value): 32767 fits, 32768 fails.
        let mut exact_surrogate = "a".repeat(MAX_TARGET_NAME_UTF16 - 4);
        exact_surrogate.push('🚀');
        assert_eq!(
            format_target_name("s", &exact_surrogate)
                .unwrap()
                .encode_utf16()
                .count(),
            MAX_TARGET_NAME_UTF16
        );
        let mut with_surrogate = "a".repeat(MAX_TARGET_NAME_UTF16 - 3);
        with_surrogate.push('🚀');
        assert_eq!(with_surrogate.chars().count(), MAX_TARGET_NAME_UTF16 - 2);
        assert!(format_target_name("s", &with_surrogate).is_err());
    }

    #[test]
    fn encode_wide_nul_handles_surrogate_pairs_and_rejects_interior_nul() {
        let wide = encode_wide_nul("hi-é-🚀").unwrap();
        assert_eq!(wide.last(), Some(&0));
        assert!(wide.contains(&0xD83D) && wide.contains(&0xDE80));
        assert_eq!(
            String::from_utf16(&wide[..wide.len() - 1]).unwrap(),
            "hi-é-🚀"
        );

        assert_eq!(encode_wide_nul("").unwrap(), vec![0]);
        assert!(encode_wide_nul("\0").is_err());
        assert!(encode_wide_nul("abc\0def").is_err());
    }

    #[test]
    fn validate_blob_len_and_read_blob_enforce_bounds_without_truncation() {
        assert_eq!(
            validate_blob_len(b"").unwrap_err(),
            "Invalid keychain secret."
        );
        assert!(validate_blob_len(b"x").is_ok());
        assert!(validate_blob_len(&vec![b'a'; MAX_BLOB_BYTES]).is_ok());
        let err = validate_blob_len(&vec![b'a'; MAX_BLOB_BYTES + 1]).unwrap_err();
        assert!(err.contains("2560"));
        assert!(!err.contains("aaaa"));

        assert_eq!(validate_read_blob(1, false).unwrap(), 1);
        assert_eq!(
            validate_read_blob(MAX_BLOB_BYTES as u32, false).unwrap(),
            MAX_BLOB_BYTES
        );
        assert!(validate_read_blob(0, false).is_err());
        assert!(validate_read_blob(0, true).is_err());
        assert!(validate_read_blob(16, true).is_err());
        assert!(validate_read_blob(MAX_BLOB_BYTES as u32 + 1, false).is_err());
    }

    #[test]
    fn error_mapping_distinguishes_error_not_found() {
        assert!(is_not_found_win32(0x0000_0490));
        assert!(is_not_found_win32(1168));
        assert!(!is_not_found_win32(5));

        assert_eq!(
            map_read_error(Some(WIN32_ERROR_NOT_FOUND)),
            "Credential not found in Windows Credential Manager."
        );
        assert_eq!(
            map_read_error(Some(5)),
            "Could not read Windows Credential Manager."
        );
        assert_eq!(
            map_read_error(None),
            "Could not read Windows Credential Manager."
        );

        assert!(map_delete_error(Some(WIN32_ERROR_NOT_FOUND)).is_ok());
        assert!(map_delete_error(Some(5)).is_err());
        assert!(map_delete_error(None).is_err());
    }

    #[test]
    fn zeroize_and_decode_secret_bytes_clear_buffers() {
        let mut empty: [u8; 0] = [];
        zeroize_bytes(&mut empty);

        let mut buf = b"top-secret-bytes".to_vec();
        let orig_len = buf.len();
        zeroize_bytes(&mut buf);
        assert_eq!(buf.len(), orig_len);
        assert!(buf.iter().all(|&b| b == 0));

        let ok =
            decode_secret_bytes(ZeroizingBytes(b"utf8-secret-\xF0\x9F\x9A\x80".to_vec())).unwrap();
        assert_eq!(ok, "utf8-secret-🚀");

        let mut with_spare = Vec::with_capacity(64);
        with_spare.extend_from_slice(b"secret-prefix\xFF\xFE");
        let err = decode_secret_bytes(ZeroizingBytes(with_spare)).unwrap_err();
        assert_eq!(err, "Invalid UTF-8 in Windows Credential Manager secret.");
        assert!(!err.contains("secret-prefix"));
    }
}
