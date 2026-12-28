//! OS keychain implementation of [`wings_protocol::credentials::CryptoBackend`].
//!
//! Uses `/usr/bin/security` on macOS (passing the secret strictly on stdin via `security -i`,
//! never in argv), `secret-tool` on Linux, and Windows Credential Manager (`CredWriteW`,
//! `CredReadW`, `CredDeleteW`, `CredFree`) on Windows (storing raw UTF-8 bytes directly up to
//! 2500 bytes and chunking larger secrets up to 64 KiB across `CRED_MAX_CREDENTIAL_BLOB_SIZE` =
//! 2560-byte slots with no silent truncation). Calls panic whenever running under `cfg(test)` or
//! after [`wings_protocol::credentials::deny_os_keychain`] has been invoked.

#[cfg(any(target_os = "windows", test))]
#[path = "keychain_windows.rs"]
mod windows_backend;
#[cfg(any(target_os = "windows", test))]
#[path = "keychain_windows_chunk.rs"]
mod windows_chunk;

#[cfg(any(target_os = "macos", target_os = "linux", test))]
use base64::{Engine, engine::general_purpose::STANDARD as B64};
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
use wings_protocol::credentials::KEYCHAIN_SERVICE;
#[cfg(not(test))]
use wings_protocol::credentials::guard_os_keychain;
use wings_protocol::credentials::{CryptoBackend, StoredEnvelope, account_key};

/// Label stored alongside Linux `secret-tool` entries.
pub const KEYCHAIN_LABEL: &str = "Hermes Wings";

/// Real OS keychain backend registered by `wings-app` at startup via
/// [`wings_protocol::credentials::set_default_keychain`].
#[derive(Clone, Copy, Debug, Default)]
pub struct OsKeychainBackend;

fn guard(op: &str) {
    #[cfg(test)]
    panic!("OsKeychainBackend::{op} reached under test; tests must use RecordingKeychain");
    #[cfg(not(test))]
    guard_os_keychain(op);
}

fn is_safe_keychain_token(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_base64_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

fn resolve_account_key(account: &str) -> Result<String, String> {
    if account.trim().is_empty() {
        return Err("Invalid keychain account.".into());
    }
    Ok(account_key(account))
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn encode_secret(plaintext: &str) -> Result<String, String> {
    if plaintext.is_empty() {
        return Err("Invalid keychain secret.".into());
    }
    Ok(B64.encode(plaintext.as_bytes()))
}

fn resolve_decrypt_key(account: &str, envelope_value: &str) -> Result<String, String> {
    if envelope_value.is_empty() {
        resolve_account_key(account)
    } else if is_safe_keychain_token(envelope_value) {
        Ok(envelope_value.to_owned())
    } else {
        Err("Invalid keychain account.".into())
    }
}

#[cfg(target_os = "linux")]
fn find_secret_tool_in(path: &std::ffi::OsStr) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join("secret-tool"))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

#[cfg(target_os = "linux")]
fn secret_tool_binary() -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    find_secret_tool_in(&path)
}

#[cfg(target_os = "linux")]
fn store_secret_via(mut child: std::process::Child, encoded: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let wrote = match child.stdin.take() {
        Some(mut stdin) => stdin.write_all(encoded).is_ok(),
        None => false,
    };
    let status = child
        .wait()
        .map_err(|_| "OS keyring write failed.".to_owned())?;
    if !status.success() {
        return Err("OS keyring declined saving the credential.".to_owned());
    }
    if !wrote {
        return Err("OS keyring write failed.".to_owned());
    }
    Ok(())
}

/// Builds the macOS Keychain write as `(program, argv, stdin_payload)`. The
/// secret travels only in the stdin payload of `security -i`, never in argv.
/// Service and account are restricted to `[A-Za-z0-9._-]` and the secret to
/// base64 characters, so nothing can break out of the quoted single command.
pub fn macos_keychain_add_invocation(
    service: &str,
    account: &str,
    secret_b64: &str,
) -> Result<(&'static str, Vec<String>, String), String> {
    if !is_safe_keychain_token(service) || !is_safe_keychain_token(account) {
        return Err("Invalid keychain service or account.".into());
    }
    if !is_base64_token(secret_b64) {
        return Err("Invalid keychain secret encoding.".into());
    }
    let payload =
        format!("add-generic-password -U -s \"{service}\" -a \"{account}\" -w \"{secret_b64}\"\n");
    Ok(("/usr/bin/security", vec!["-i".to_owned()], payload))
}

impl CryptoBackend for OsKeychainBackend {
    fn encrypt(&self, account: &str, plaintext: &str) -> Result<StoredEnvelope, String> {
        guard("encrypt");
        let key = resolve_account_key(account)?;
        #[cfg(target_os = "macos")]
        {
            use std::io::Write;
            use std::process::{Command, Stdio};
            let encoded = encode_secret(plaintext)?;
            const DECLINED: &str = "macOS Keychain declined saving the credential.";
            // The secret goes to `security -i` on stdin, never into argv, so
            // other local processes cannot read it from the process table.
            let (program, args, payload) =
                macos_keychain_add_invocation(KEYCHAIN_SERVICE, &key, &encoded)
                    .map_err(|_| DECLINED.to_owned())?;
            let mut child = Command::new(program)
                .args(&args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|_| "Could not access macOS Keychain.".to_owned())?;
            let wrote = match child.stdin.take() {
                Some(mut stdin) => stdin.write_all(payload.as_bytes()).is_ok(),
                None => false,
            };
            let status = child
                .wait()
                .map_err(|_| "Could not access macOS Keychain.".to_owned())?;
            if !status.success() {
                return Err(DECLINED.to_owned());
            }
            if !wrote {
                return Err("Could not access macOS Keychain.".to_owned());
            }
            // Interactive mode can exit 0 when the inner command failed, so
            // confirm by reading the item back (secret arrives on stdout).
            let check = Command::new("/usr/bin/security")
                .args([
                    "find-generic-password",
                    "-s",
                    KEYCHAIN_SERVICE,
                    "-a",
                    &key,
                    "-w",
                ])
                .stdin(Stdio::null())
                .output()
                .map_err(|_| "Could not access macOS Keychain.".to_owned())?;
            if !check.status.success() || String::from_utf8_lossy(&check.stdout).trim() != encoded {
                return Err(DECLINED.to_owned());
            }
            Ok(StoredEnvelope {
                encoding: "keychain".into(),
                value: key,
            })
        }
        #[cfg(target_os = "linux")]
        {
            use std::process::{Command, Stdio};
            let encoded = encode_secret(plaintext)?;
            let bin = secret_tool_binary()
                .ok_or_else(|| "No OS keyring service (secret-tool) was found.".to_owned())?;
            let label = format!("--label={KEYCHAIN_LABEL}");
            let child = Command::new(bin)
                .args([
                    "store",
                    label.as_str(),
                    "service",
                    KEYCHAIN_SERVICE,
                    "account",
                    &key,
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|_| "No OS keyring service (secret-tool) was found.".to_owned())?;
            store_secret_via(child, encoded.as_bytes())?;
            Ok(StoredEnvelope {
                encoding: "keychain".into(),
                value: key,
            })
        }
        #[cfg(target_os = "windows")]
        {
            windows_backend::write_secret(KEYCHAIN_SERVICE, &key, plaintext)?;
            Ok(StoredEnvelope {
                encoding: "keychain".into(),
                value: key,
            })
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            if plaintext.is_empty() {
                return Err("Invalid keychain secret.".into());
            }
            let _ = key;
            Err("OS keychain encryption is unavailable on this platform.".into())
        }
    }

    fn decrypt(&self, account: &str, envelope: &StoredEnvelope) -> Result<String, String> {
        if envelope.encoding != "keychain" {
            return Ok(envelope.value.clone());
        }
        guard("decrypt");
        let key = resolve_decrypt_key(account, &envelope.value)?;
        #[cfg(target_os = "macos")]
        {
            use std::process::{Command, Stdio};
            let output = Command::new("/usr/bin/security")
                .args([
                    "find-generic-password",
                    "-s",
                    KEYCHAIN_SERVICE,
                    "-a",
                    &key,
                    "-w",
                ])
                .stdin(Stdio::null())
                .output()
                .map_err(|_| "Could not read macOS Keychain.".to_owned())?;
            if !output.status.success() {
                return Err("Credential not found in macOS Keychain.".to_owned());
            }
            let b64 = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            let raw = B64
                .decode(b64)
                .map_err(|_| "Corrupted keychain secret.".to_owned())?;
            String::from_utf8(raw).map_err(|_| "Invalid UTF-8 in keychain secret.".into())
        }
        #[cfg(target_os = "linux")]
        {
            use std::process::{Command, Stdio};
            let bin =
                secret_tool_binary().ok_or_else(|| "Could not read OS keyring.".to_owned())?;
            let output = Command::new(bin)
                .args(["lookup", "service", KEYCHAIN_SERVICE, "account", &key])
                .stdin(Stdio::null())
                .output()
                .map_err(|_| "Could not read OS keyring.".to_owned())?;
            if !output.status.success() {
                return Err("Credential not found in OS keyring.".to_owned());
            }
            let b64 = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            let raw = B64
                .decode(b64)
                .map_err(|_| "Corrupted keyring secret.".to_owned())?;
            String::from_utf8(raw).map_err(|_| "Invalid UTF-8 in keyring secret.".into())
        }
        #[cfg(target_os = "windows")]
        {
            windows_backend::read_secret(KEYCHAIN_SERVICE, &key)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = key;
            Err("OS keychain decryption is unavailable on this platform.".into())
        }
    }

    fn delete(&self, account: &str) {
        guard("delete");
        let Ok(key) = resolve_account_key(account) else {
            return;
        };
        #[cfg(target_os = "macos")]
        {
            use std::process::{Command, Stdio};
            let _ = Command::new("/usr/bin/security")
                .args([
                    "delete-generic-password",
                    "-s",
                    KEYCHAIN_SERVICE,
                    "-a",
                    &key,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        #[cfg(target_os = "linux")]
        {
            use std::process::{Command, Stdio};
            let Some(bin) = secret_tool_binary() else {
                return;
            };
            let _ = Command::new(bin)
                .args(["clear", "service", KEYCHAIN_SERVICE, "account", &key])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        #[cfg(target_os = "windows")]
        {
            windows_backend::delete_secret(KEYCHAIN_SERVICE, &key);
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = key;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wings_protocol::credentials::{
        CredentialStore, deny_os_keychain, mock_keychain_calls_for, os_keychain_denied,
    };

    #[test]
    fn macos_keychain_add_keeps_secret_out_of_argv() {
        let key = account_key("https://example.test");
        let secret = B64.encode(b"super-secret-token");
        let (program, args, payload) =
            macos_keychain_add_invocation(KEYCHAIN_SERVICE, &key, &secret).unwrap();
        assert_eq!(program, "/usr/bin/security");
        assert_eq!(args, vec!["-i".to_owned()]);
        assert!(args.iter().all(|a| !a.contains(&secret)));
        assert!(!program.contains(&secret));
        assert_eq!(
            payload,
            format!("add-generic-password -U -s \"hermes-wings\" -a \"{key}\" -w \"{secret}\"\n")
        );
        assert_eq!(payload.matches('\n').count(), 1);
    }

    #[test]
    fn macos_keychain_add_rejects_command_injection() {
        let secret = B64.encode(b"tok");
        for bad in [
            "acct\" -w x\ndelete-keychain login.keychain",
            "acct\ndump-keychain",
            "acct\"",
            "acct x",
            "acct'",
            "-acct",
            "--flag",
            "",
        ] {
            assert!(macos_keychain_add_invocation(KEYCHAIN_SERVICE, bad, &secret).is_err());
            assert!(macos_keychain_add_invocation(bad, "acct", &secret).is_err());
        }
        for bad_secret in ["a b", "a\"b", "a\nb", ""] {
            assert!(macos_keychain_add_invocation(KEYCHAIN_SERVICE, "acct", bad_secret).is_err());
        }
    }

    #[test]
    fn os_keychain_panics_when_denied_and_never_touches_host() {
        deny_os_keychain();
        assert!(os_keychain_denied());
        assert_eq!(KEYCHAIN_SERVICE, "hermes-wings");
        assert_eq!(KEYCHAIN_LABEL, "Hermes Wings");

        // Plain envelopes bypass the OS keychain guard cleanly.
        let plain = StoredEnvelope {
            encoding: "plain".into(),
            value: "plaintext-value".into(),
        };
        assert_eq!(
            OsKeychainBackend.decrypt("x", &plain).unwrap(),
            "plaintext-value"
        );

        let dir = std::env::temp_dir().join(format!("wings-kc-test-{}", uuid::Uuid::new_v4()));
        let url = "https://default-store.example.test";
        let mut store = CredentialStore::open_dir(dir.clone());
        store.save_session_token(url, "t").unwrap();
        store.set_keychain_encryption(true).unwrap();
        store.clear_url(url).unwrap();
        assert_eq!(
            mock_keychain_calls_for(url),
            vec![format!("encrypt {url}"), format!("delete {url}")]
        );
        let _ = std::fs::remove_dir_all(dir);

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
                "OsKeychainBackend::{op} must panic when denied or under test"
            );
        }
    }

    #[test]
    fn account_key_and_secret_validation_reject_empty_and_unsafe_inputs() {
        for bad_account in ["", " ", "\t\n"] {
            assert!(resolve_account_key(bad_account).is_err());
            assert!(resolve_decrypt_key(bad_account, "").is_err());
        }
        let valid_key = resolve_account_key("https://example.test").unwrap();
        assert_eq!(valid_key, account_key("https://example.test"));
        assert_eq!(
            resolve_decrypt_key("https://example.test", "").unwrap(),
            valid_key
        );
        assert_eq!(
            resolve_decrypt_key("", &valid_key).unwrap(),
            valid_key,
            "explicit valid envelope key still decrypts without re-hashing account"
        );
        for bad_env in ["-w", "--help", " ", "a b", "a\"b", "a\nb", "a\0b"] {
            assert_eq!(
                resolve_decrypt_key("https://example.test", bad_env).unwrap_err(),
                "Invalid keychain account."
            );
        }
        assert!(encode_secret("").is_err());
        let sample = "sample-keychain-secret-1234";
        assert_eq!(
            encode_secret(sample).unwrap(),
            B64.encode(sample.as_bytes())
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_store_secret_via_reports_missing_stdin_and_failure_without_echo() {
        use std::process::{Command, Stdio};
        let secret_b64 = B64.encode(b"sample-keychain-secret-5678");

        let ok_child = Command::new("sh")
            .args(["-c", "cat >/dev/null"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        assert!(store_secret_via(ok_child, secret_b64.as_bytes()).is_ok());

        // Child exits 0 without a writable stdin pipe: must fail rather than claiming success.
        let no_stdin = Command::new("sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let err = store_secret_via(no_stdin, secret_b64.as_bytes()).unwrap_err();
        assert_eq!(err, "OS keyring write failed.");
        assert!(!err.contains(&secret_b64));

        // Child exits non-zero: must report declined without echoing the secret.
        let declined = Command::new("sh")
            .args(["-c", "exit 1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let err = store_secret_via(declined, secret_b64.as_bytes()).unwrap_err();
        assert_eq!(err, "OS keyring declined saving the credential.");
        assert!(!err.contains(&secret_b64));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_find_secret_tool_skips_relative_non_executable_and_dirs() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use std::path::PathBuf;

        let root = std::env::temp_dir().join(format!("wings-kc-path-{}", uuid::Uuid::new_v4()));
        let subdir_holder = root.join("dir_holder");
        let nonexec_dir = root.join("nonexec");
        let exec_dir = root.join("exec");
        fs::create_dir_all(subdir_holder.join("secret-tool")).unwrap();
        fs::create_dir_all(&nonexec_dir).unwrap();
        fs::create_dir_all(&exec_dir).unwrap();

        let nonexec = nonexec_dir.join("secret-tool");
        fs::write(&nonexec, b"nope").unwrap();
        fs::set_permissions(&nonexec, fs::Permissions::from_mode(0o644)).unwrap();

        let exec = exec_dir.join("secret-tool");
        fs::write(&exec, b"ok").unwrap();
        fs::set_permissions(&exec, fs::Permissions::from_mode(0o755)).unwrap();

        let joined = std::env::join_paths([
            PathBuf::new(),
            PathBuf::from("."),
            PathBuf::from("relative/bin"),
            subdir_holder.clone(),
            nonexec_dir.clone(),
            exec_dir,
        ])
        .unwrap();
        assert_eq!(find_secret_tool_in(&joined), Some(exec));

        let missing =
            std::env::join_paths([PathBuf::from("."), subdir_holder, nonexec_dir]).unwrap();
        assert_eq!(find_secret_tool_in(&missing), None);
        assert_eq!(find_secret_tool_in(std::ffi::OsStr::new("")), None);
        let _ = fs::remove_dir_all(root);
    }
}
