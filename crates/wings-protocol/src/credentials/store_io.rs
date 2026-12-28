//! Symlink-safe, size-bounded file I/O helpers for [`super::CredentialStore`].

use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    path::Path,
};
use uuid::Uuid;

/// Maximum accepted size for `credentials.json` (2 MiB).
pub(super) const MAX_CRED_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum accepted size for `secure-token-storage.json` and `active-session.json` (64 KiB).
pub(super) const MAX_POLICY_FILE_BYTES: u64 = 64 * 1024;

/// `O_NOFOLLOW | O_NONBLOCK` matching `wings_platform::app_log` without pulling in `libc`.
#[cfg(unix)]
pub(super) fn open_nofollow_nonblock() -> i32 {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", _) => 0x0100 | 0x0004,
        ("linux", "aarch64" | "arm" | "powerpc" | "powerpc64") => 0o100000 | 0o4000,
        ("linux", "x86_64" | "x86" | "riscv64" | "loongarch64" | "s390x") => 0o400000 | 0o4000,
        _ => 0,
    }
}

/// Returns true iff `dir` is absolute and resolves (without following a final symlink)
/// to a real directory. Trailing separators are stripped first so POSIX `lstat` cannot
/// traverse a symlinked directory path.
pub(super) fn is_real_dir(dir: &Path) -> bool {
    let normalized = dir.components().as_path();
    normalized.is_absolute()
        && fs::symlink_metadata(normalized).is_ok_and(|meta| meta.file_type().is_dir())
}

/// Opens `path` read-only without following symlinks or blocking on FIFOs, verifying
/// that the opened descriptor is still the same regular file inspected beforehand.
pub(super) fn open_regular_nofollow(path: &Path) -> io::Result<File> {
    let before = fs::symlink_metadata(path)?;
    if !before.file_type().is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "path is not a regular file",
        ));
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(open_nofollow_nonblock());
    }
    let file = opts.open(path)?;
    let opened = file.metadata()?;
    if !opened.file_type().is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "path is not a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.dev() != before.dev() || opened.ino() != before.ino() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "path changed while opening",
            ));
        }
    }
    Ok(file)
}

/// Reads `dir/name` up to `max_bytes`, rejecting symlinked/non-directory parents,
/// symlinks, non-regular files, and files strictly larger than `max_bytes`.
pub(crate) fn read_regular_in_dir(dir: &Path, name: &str, max_bytes: u64) -> io::Result<Vec<u8>> {
    let normalized = dir.components().as_path();
    if !is_real_dir(normalized) {
        let kind = if normalized.is_absolute()
            && fs::symlink_metadata(normalized).is_err_and(|e| e.kind() == ErrorKind::NotFound)
        {
            ErrorKind::NotFound
        } else {
            ErrorKind::InvalidInput
        };
        return Err(io::Error::new(
            kind,
            "credential directory is not a regular directory",
        ));
    }
    let file = open_regular_nofollow(&normalized.join(name))?;
    let len = file.metadata()?.len();
    if len > max_bytes {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "credential file exceeds size limit",
        ));
    }
    let cap = usize::try_from(len).unwrap_or(0).min(64 * 1024);
    let mut buf = Vec::with_capacity(cap);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "credential file exceeds size limit",
        ));
    }
    Ok(buf)
}

/// Like [`read_regular_in_dir`], mapping `ErrorKind::NotFound` to `Ok(None)` while
/// preserving safety and size errors.
pub(super) fn read_regular_optional(
    dir: &Path,
    name: &str,
    max_bytes: u64,
) -> io::Result<Option<Vec<u8>>> {
    match read_regular_in_dir(dir, name, max_bytes) {
        Ok(raw) => Ok(Some(raw)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn ensure_real_dir(dir: &Path) -> Result<(), String> {
    let err = || "Could not create credential directory.".to_owned();
    let dir = dir.components().as_path();
    if !dir.is_absolute() {
        return Err(err());
    }
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_dir() => return Ok(()),
        Ok(_) => return Err(err()),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(_) => return Err(err()),
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(|_| err())?;
    is_real_dir(dir).then_some(()).ok_or_else(err)
}

fn reject_non_regular_target(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => Ok(()),
        Ok(_) => Err("Could not write credential file.".to_owned()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(_) => Err("Could not write credential file.".to_owned()),
    }
}

/// Atomically writes `data` to `path` with `0o600` permissions on Unix, refusing
/// symlinked parent directories and symlinked/non-regular target files.
pub(crate) fn atomic_write_0600(path: &Path, data: &[u8]) -> Result<(), String> {
    let raw = path.as_os_str().as_encoded_bytes();
    if raw.is_empty()
        || raw.contains(&b'\0')
        || matches!(raw.last(), Some(b'/' | b'\\'))
        || raw.ends_with(b"/.")
        || raw.ends_with(b"\\.")
    {
        return Err("Could not write credential file.".to_owned());
    }
    let Some(file_name) = path.file_name() else {
        return Err("Could not write credential file.".to_owned());
    };
    let Some(raw_parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err("Could not write credential file.".to_owned());
    };
    let parent = raw_parent.components().as_path();
    ensure_real_dir(parent)?;
    let dest = parent.join(file_name);
    reject_non_regular_target(&dest)?;

    let stem = file_name.to_str().unwrap_or("credentials");
    let tmp = parent.join(format!(".{stem}.{}.tmp", Uuid::new_v4()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(open_nofollow_nonblock());
    }
    let mut file = opts
        .open(&tmp)
        .map_err(|_| "Could not write credential file.".to_owned())?;
    let res = (|| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(data)?;
        file.sync_all()
    })();
    drop(file);
    if res.is_err() || !is_real_dir(parent) || reject_non_regular_target(&dest).is_err() {
        let _ = fs::remove_file(&tmp);
        return Err("Could not persist credential file.".to_owned());
    }
    fs::rename(&tmp, &dest).map_err(|_| {
        let _ = fs::remove_file(&tmp);
        "Could not persist credential file.".to_owned()
    })
}

/// Removes `dir/name` only when `dir` is a real directory and `dir/name` is a regular file.
pub(super) fn remove_regular_in_dir(dir: &Path, name: &str) {
    let normalized = dir.components().as_path();
    if !is_real_dir(normalized) {
        return;
    }
    let path = normalized.join(name);
    if fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_file()) {
        let _ = fs::remove_file(&path);
    }
}

/// Best-effort rollback helper: restores `prior` bytes via [`atomic_write_0600`], or
/// removes `dir/name` when it was previously absent.
pub(super) fn restore_or_remove_in_dir(dir: &Path, name: &str, prior: Option<&[u8]>) {
    match prior {
        Some(raw) => {
            let _ = atomic_write_0600(&dir.join(name), raw);
        }
        None => remove_regular_in_dir(dir, name),
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{
        ACTIVE_SESSION_FILE, CREDENTIALS_FILE, CryptoBackend, POLICY_FILE, RecordingKeychain,
        SecretStoragePolicy, StoredEnvelope, StoredRecord,
    };
    use super::super::CredentialStore;
    use super::*;
    use std::{
        collections::{HashMap, HashSet},
        path::PathBuf,
        sync::{Arc, Mutex},
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            Self(std::env::temp_dir().join(format!("wings-cred-io-{tag}-{}", Uuid::new_v4())))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            #[cfg(unix)]
            if fs::symlink_metadata(&self.0).is_ok_and(|m| m.file_type().is_dir()) {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
            }
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Default)]
    struct ScriptedKeychain {
        inner: RecordingKeychain,
        fail_encrypt: Mutex<HashSet<String>>,
        fail_decrypt: Mutex<HashSet<String>>,
    }

    impl ScriptedKeychain {
        fn seed(&self, url: &str, token: &str) -> StoredEnvelope {
            let plain = serde_json::to_string(&StoredRecord {
                session_token: Some(token.to_owned()),
                ..Default::default()
            })
            .unwrap();
            self.inner.seed(url, &plain)
        }

        fn set_fail_encrypt(&self, url: &str, fail: bool) {
            let mut guard = self.fail_encrypt.lock().unwrap();
            if fail {
                guard.insert(url.to_owned());
            } else {
                guard.remove(url);
            }
        }

        fn set_fail_decrypt(&self, url: &str, fail: bool) {
            let mut guard = self.fail_decrypt.lock().unwrap();
            if fail {
                guard.insert(url.to_owned());
            } else {
                guard.remove(url);
            }
        }

        fn contains(&self, url: &str) -> bool {
            self.inner.contains(url)
        }

        fn calls(&self) -> Vec<String> {
            self.inner.calls()
        }
    }

    impl CryptoBackend for ScriptedKeychain {
        fn encrypt(&self, account: &str, plaintext: &str) -> Result<StoredEnvelope, String> {
            if self.fail_encrypt.lock().unwrap().contains(account) {
                return Err(format!("scripted encrypt failure for {account}"));
            }
            self.inner.encrypt(account, plaintext)
        }

        fn decrypt(&self, account: &str, envelope: &StoredEnvelope) -> Result<String, String> {
            if self.fail_decrypt.lock().unwrap().contains(account) {
                return Err(format!("scripted decrypt failure for {account}"));
            }
            self.inner.decrypt(account, envelope)
        }

        fn delete(&self, account: &str) {
            self.inner.delete(account);
        }
    }

    fn plain_env(token: &str) -> StoredEnvelope {
        StoredEnvelope {
            encoding: "plain".into(),
            value: serde_json::to_string(&StoredRecord {
                session_token: Some(token.to_owned()),
                ..Default::default()
            })
            .unwrap(),
        }
    }

    fn write_json<T: serde::Serialize>(path: &Path, value: &T) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    }

    fn read_envelopes_map(dir: &Path) -> HashMap<String, StoredEnvelope> {
        serde_json::from_slice(&fs::read(dir.join(CREDENTIALS_FILE)).unwrap()).unwrap()
    }

    fn has_tmp_files(dir: &Path) -> bool {
        fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_files_and_parent_dirs_on_read_and_write() {
        use std::os::unix::fs::symlink;

        if matches!(std::env::consts::OS, "linux" | "macos") {
            assert_ne!(open_nofollow_nonblock(), 0);
        }

        let root = TempDir::new("sym");
        let dir = root.0.join("store");
        let outside = root.0.join("outside");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let target_cred = outside.join("cred.json");
        let mut map = HashMap::new();
        map.insert("https://leak.example.test", plain_env("tok-outside"));
        write_json(&target_cred, &map);
        let cred_before = fs::read(&target_cred).unwrap();
        let target_pol = outside.join("pol.json");
        write_json(
            &target_pol,
            &SecretStoragePolicy {
                on: true,
                migrated: true,
            },
        );
        let pol_before = fs::read(&target_pol).unwrap();
        let target_act = outside.join("act.json");
        fs::write(
            &target_act,
            br#"{"id":"x","url":"https://leak.example.test","oauth":false}"#,
        )
        .unwrap();

        symlink(&target_cred, dir.join(CREDENTIALS_FILE)).unwrap();
        symlink(&target_pol, dir.join(POLICY_FILE)).unwrap();
        symlink(&target_act, dir.join(ACTIVE_SESSION_FILE)).unwrap();

        let kc = Arc::new(RecordingKeychain::default());
        let mut store = CredentialStore::with_keychain(dir.clone(), kc);
        assert!(
            store
                .load_session_token("https://leak.example.test")
                .is_none()
        );
        assert!(!store.policy().on && store.load_active().is_none());
        assert!(
            store
                .save_session_token("https://new.example.test", "tok-new")
                .is_err()
        );
        assert!(store.set_keychain_encryption(true).is_err());
        assert!(
            store
                .set_active("a", "https://new.example.test", false)
                .is_err()
        );
        assert!(store.load_active().is_none());
        assert_eq!(fs::read(&target_cred).unwrap(), cred_before);
        assert_eq!(fs::read(&target_pol).unwrap(), pol_before);
        assert!(!has_tmp_files(&dir));

        // Dangling symlink target is also rejected on read and write.
        let dangling = dir.join("dangling.json");
        symlink(outside.join("does-not-exist"), &dangling).unwrap();
        assert!(read_regular_in_dir(&dir, "dangling.json", 1024).is_err());
        assert!(atomic_write_0600(&dangling, b"{}").is_err());
        assert!(!outside.join("does-not-exist").exists());

        // Symlinked parent directory (including trailing slash) is rejected.
        let real_dir = root.0.join("real");
        fs::create_dir_all(&real_dir).unwrap();
        write_json(&real_dir.join(CREDENTIALS_FILE), &map);
        let link_dir = root.0.join("link");
        symlink(&real_dir, &link_dir).unwrap();
        let link_slash = PathBuf::from(format!("{}/", link_dir.display()));
        assert!(!is_real_dir(&link_dir));
        assert!(!is_real_dir(&link_slash));
        assert!(read_regular_in_dir(&link_dir, CREDENTIALS_FILE, MAX_CRED_FILE_BYTES).is_err());
        assert!(read_regular_in_dir(&link_slash, CREDENTIALS_FILE, MAX_CRED_FILE_BYTES).is_err());
        assert!(atomic_write_0600(&link_dir.join("out.json"), b"{}").is_err());
        assert!(atomic_write_0600(&link_slash.join("out.json"), b"{}").is_err());
        assert!(!real_dir.join("out.json").exists());

        // Dangling symlink parent directory is rejected without creating its target.
        let dangling_target = root.0.join("missing-parent");
        let dangling_dir = root.0.join("dangling-link");
        symlink(&dangling_target, &dangling_dir).unwrap();
        assert!(!is_real_dir(&dangling_dir));
        assert!(read_regular_in_dir(&dangling_dir, CREDENTIALS_FILE, 1024).is_err());
        assert!(atomic_write_0600(&dangling_dir.join("out.json"), b"{}").is_err());
        assert!(!dangling_target.exists());

        // Symlinked policy beside a real keychain credentials file must not trigger migration.
        let guarded = root.0.join("guarded");
        fs::create_dir_all(&guarded).unwrap();
        let kc_guard = Arc::new(RecordingKeychain::default());
        let raw_stay = r#"{"sessionToken":"tok-stay"}"#;
        let kc_map = HashMap::from([(
            "https://stay.example.test",
            kc_guard.seed("https://stay.example.test", raw_stay),
        )]);
        write_json(&guarded.join(CREDENTIALS_FILE), &kc_map);
        symlink(&target_pol, guarded.join(POLICY_FILE)).unwrap();
        let g_store = CredentialStore::with_keychain(guarded.clone(), kc_guard.clone());
        assert!(!g_store.policy().on && kc_guard.calls().is_empty());
        assert_eq!(
            read_envelopes_map(&guarded)["https://stay.example.test"].encoding,
            "keychain"
        );
    }

    #[test]
    fn rejects_directory_targets_and_relative_dirs() {
        let root = TempDir::new("nonreg");
        fs::create_dir_all(root.0.join(CREDENTIALS_FILE)).unwrap();
        assert!(read_regular_in_dir(&root.0, CREDENTIALS_FILE, MAX_CRED_FILE_BYTES).is_err());
        assert!(atomic_write_0600(&root.0.join(CREDENTIALS_FILE), b"{}").is_err());
        assert!(!has_tmp_files(&root.0));
        let rel = Path::new("relative/cred-dir");
        assert!(!is_real_dir(rel) && read_regular_in_dir(rel, CREDENTIALS_FILE, 1024).is_err());
        assert!(atomic_write_0600(&rel.join(CREDENTIALS_FILE), b"{}").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_enforces_0600_mode_on_new_and_existing_files() {
        use std::os::unix::fs::PermissionsExt;
        let root = TempDir::new("mode");
        let target = root.0.join(CREDENTIALS_FILE);
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        atomic_write_0600(&target, b"{\"a\":1}").unwrap();
        assert_eq!(
            (mode(&target), fs::read(&target).unwrap()),
            (0o600, b"{\"a\":1}".to_vec())
        );
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        atomic_write_0600(&target, b"{\"a\":2}").unwrap();
        assert_eq!(
            (mode(&target), fs::read(&target).unwrap()),
            (0o600, b"{\"a\":2}".to_vec())
        );
        assert!(!has_tmp_files(&root.0));
    }

    #[test]
    fn rejects_oversized_credential_policy_and_active_files() {
        let root = TempDir::new("size");
        fs::create_dir_all(&root.0).unwrap();

        let mut exact = b"{}".to_vec();
        exact.resize(MAX_CRED_FILE_BYTES as usize, b' ');
        fs::write(root.0.join(CREDENTIALS_FILE), &exact).unwrap();
        let got = read_regular_in_dir(&root.0, CREDENTIALS_FILE, MAX_CRED_FILE_BYTES).unwrap();
        assert_eq!(got.len(), MAX_CRED_FILE_BYTES as usize);
        let mut big_cred = br#"{"https://big.example.test":{"encoding":"plain","value":"{\"sessionToken\":\"tok-big\"}"}}"#.to_vec();
        big_cred.resize(MAX_CRED_FILE_BYTES as usize + 1, b' ');
        fs::write(root.0.join(CREDENTIALS_FILE), &big_cred).unwrap();
        let err = read_regular_in_dir(&root.0, CREDENTIALS_FILE, MAX_CRED_FILE_BYTES).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);
        let mut big_pol = br#"{"on":true,"migrated":true}"#.to_vec();
        big_pol.resize(MAX_POLICY_FILE_BYTES as usize + 1, b' ');
        fs::write(root.0.join(POLICY_FILE), &big_pol).unwrap();
        let perr = read_regular_in_dir(&root.0, POLICY_FILE, MAX_POLICY_FILE_BYTES).unwrap_err();
        assert_eq!(perr.kind(), ErrorKind::InvalidData);

        let mut big_act = br#"{"id":"a","url":"https://big.example.test","oauth":false}"#.to_vec();
        big_act.resize(MAX_POLICY_FILE_BYTES as usize + 1, b' ');
        fs::write(root.0.join(ACTIVE_SESSION_FILE), &big_act).unwrap();

        let kc = Arc::new(RecordingKeychain::default());
        let mut store = CredentialStore::with_keychain(root.0.clone(), kc.clone());
        let u = "https://big.example.test";
        assert!(store.load_session_token(u).is_none() && !store.policy().on);
        assert!(store.load_active().is_none());
        assert_eq!(fs::read(root.0.join(POLICY_FILE)).unwrap(), big_pol);
        store.policy.on = true;
        let snap = store.snapshot(u);
        assert!(store.save_session_token(u, "tok").is_err());
        assert!(store.save_session_token_checked(u, "tok", true).is_err());
        let tok = super::super::super::NativeTokenSet {
            access_token: "a".into(),
            ..Default::default()
        };
        let o = store.save_oauth_checked(u, tok).unwrap_err();
        let h = store.save_headers_checked(u, vec![]).unwrap_err();
        assert!(
            !o.keychain_written && !h.keychain_written && store.save_headers(u, vec![]).is_err()
        );
        assert!(store.clear_url(u).is_err() && store.restore(snap, false).is_err());
        assert!(store.set_keychain_encryption(false).is_err());
        assert_eq!(fs::read(root.0.join(CREDENTIALS_FILE)).unwrap(), big_cred);
        assert!(kc.calls().is_empty());
        // Absent policy + oversized credentials must skip migration without writing policy.
        fs::remove_file(root.0.join(POLICY_FILE)).unwrap();
        let m_store = CredentialStore::with_keychain(root.0.clone(), kc.clone());
        assert!(!m_store.policy().migrated && !root.0.join(POLICY_FILE).exists());
        assert_eq!(fs::read(root.0.join(CREDENTIALS_FILE)).unwrap(), big_cred);
        assert!(kc.calls().is_empty());
    }

    #[test]
    fn preserves_undecryptable_envelope_across_toggles_without_deleting_key() {
        let root = TempDir::new("preserve");
        let kc = Arc::new(ScriptedKeychain::default());
        let good = "https://good.example.test";
        let locked = "https://locked.example.test";
        let plain = "https://plain.example.test";

        let good_env = kc.seed(good, "tok-good");
        let locked_env = kc.seed(locked, "tok-locked");
        kc.set_fail_decrypt(locked, true);

        let mut map = HashMap::new();
        map.insert(good, good_env);
        map.insert(locked, locked_env.clone());
        map.insert(plain, plain_env("tok-plain"));
        write_json(
            &root.0.join(POLICY_FILE),
            &SecretStoragePolicy {
                on: true,
                migrated: true,
            },
        );
        write_json(&root.0.join(CREDENTIALS_FILE), &map);

        let mut store = CredentialStore::with_keychain(root.0.clone(), kc.clone());
        assert_eq!(store.load_session_token(good).as_deref(), Some("tok-good"));
        assert_eq!(
            store.load_session_token(plain).as_deref(),
            Some("tok-plain")
        );
        assert!(store.load_session_token(locked).is_none());

        store.set_keychain_encryption(false).unwrap();
        assert!(!kc.contains(good) && kc.contains(locked));
        assert!(!kc.calls().contains(&format!("delete {locked}")));
        assert!(!kc.calls().contains(&format!("delete {plain}")));
        let disk = read_envelopes_map(&root.0);
        assert_eq!(
            (disk[good].encoding.as_str(), disk[plain].encoding.as_str()),
            ("plain", "plain")
        );
        assert_eq!(disk[locked], locked_env);

        // Toggling back ON preserves the uncached keychain envelope untouched.
        let calls_before = kc.calls().len();
        store.set_keychain_encryption(true).unwrap();
        assert!(
            !kc.calls()[calls_before..]
                .iter()
                .any(|c| c.ends_with(locked))
        );
        let disk = read_envelopes_map(&root.0);
        assert_eq!(disk[locked], locked_env);

        // Unlocking lets a fresh store recover the preserved record.
        kc.set_fail_decrypt(locked, false);
        let r = CredentialStore::with_keychain(root.0.clone(), kc);
        assert_eq!(r.load_session_token(good).as_deref(), Some("tok-good"));
        assert_eq!(r.load_session_token(plain).as_deref(), Some("tok-plain"));
        assert_eq!(r.load_session_token(locked).as_deref(), Some("tok-locked"));
    }

    #[test]
    fn mid_loop_encrypt_failure_deletes_only_newly_created_keychain_entries() {
        let root = TempDir::new("midloop");
        let kc = Arc::new(ScriptedKeychain::default());
        let a = "https://a.example.test";
        let b = "https://b.example.test";
        let c = "https://c.example.test";

        let b_env = kc.seed(b, "tok-b-old");
        let mut map = HashMap::new();
        map.insert(a, plain_env("tok-a"));
        map.insert(b, b_env);
        map.insert(c, plain_env("tok-c"));
        write_json(
            &root.0.join(POLICY_FILE),
            &SecretStoragePolicy {
                on: false,
                migrated: true,
            },
        );
        write_json(&root.0.join(CREDENTIALS_FILE), &map);
        let disk_before = fs::read(root.0.join(CREDENTIALS_FILE)).unwrap();

        let mut store = CredentialStore::with_keychain(root.0.clone(), kc.clone());
        store.cache.insert(
            b.to_owned(),
            StoredRecord {
                session_token: Some("tok-b-new".into()),
                ..Default::default()
            },
        );
        kc.set_fail_encrypt(c, true);

        assert!(store.set_keychain_encryption(true).is_err() && !store.policy().on);
        assert!(!kc.contains(a) && kc.contains(b));
        assert!(!kc.calls().contains(&format!("delete {b}")));
        assert_eq!(
            fs::read(root.0.join(CREDENTIALS_FILE)).unwrap(),
            disk_before
        );
        assert_eq!(store.load_session_token(a).as_deref(), Some("tok-a"));
        assert_eq!(store.load_session_token(b).as_deref(), Some("tok-b-new"));
        assert_eq!(store.load_session_token(c).as_deref(), Some("tok-c"));
    }

    #[cfg(unix)]
    #[test]
    fn write_envelopes_failure_rolls_back_new_keychain_entries() {
        use std::os::unix::fs::PermissionsExt;
        let root = TempDir::new("wenv-fail");
        let kc = Arc::new(RecordingKeychain::default());
        let url = "https://wenv.example.test";
        let mut store = CredentialStore::with_keychain(root.0.clone(), kc.clone());
        store.save_session_token(url, "tok-wenv").unwrap();
        let disk_before = fs::read(root.0.join(CREDENTIALS_FILE)).unwrap();
        fs::set_permissions(&root.0, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(store.set_keychain_encryption(true).is_err());
        fs::set_permissions(&root.0, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!store.policy().on && !kc.contains(url) && !has_tmp_files(&root.0));
        assert_eq!(
            fs::read(root.0.join(CREDENTIALS_FILE)).unwrap(),
            disk_before
        );
    }

    #[test]
    fn write_policy_failure_restores_or_removes_credentials_file() {
        let block_policy = |dir: &Path, decoy: &Path| {
            let pol = dir.join(POLICY_FILE);
            let _ = fs::remove_file(&pol);
            #[cfg(unix)]
            {
                fs::write(decoy, b"keep-decoy").unwrap();
                std::os::unix::fs::symlink(decoy, &pol).unwrap();
            }
            #[cfg(not(unix))]
            {
                let _ = decoy;
                fs::create_dir(&pol).unwrap();
            }
        };

        // 1. ON -> OFF: restores encrypted credentials.json, preserves policy=true and keychain item.
        let r1 = TempDir::new("wpol-off");
        let kc1 = Arc::new(RecordingKeychain::default());
        let url = "https://wpol.example.test";
        let mut s1 = CredentialStore::with_keychain(r1.0.clone(), kc1.clone());
        s1.set_keychain_encryption(true).unwrap();
        s1.save_session_token(url, "tok-secret").unwrap();
        let enc_before = fs::read(r1.0.join(CREDENTIALS_FILE)).unwrap();
        let decoy1 = r1.0.join("decoy-policy");
        block_policy(&r1.0, &decoy1);
        assert!(s1.set_keychain_encryption(false).is_err());
        assert!(s1.policy().on);
        assert_eq!(fs::read(r1.0.join(CREDENTIALS_FILE)).unwrap(), enc_before);
        assert!(kc1.contains(url));
        assert_eq!(s1.load_session_token(url).as_deref(), Some("tok-secret"));
        #[cfg(unix)]
        assert_eq!(fs::read(&decoy1).unwrap(), b"keep-decoy");
        assert!(!has_tmp_files(&r1.0));

        // 2. OFF -> ON with existing credentials.json: restores plain bytes and removes new key.
        let r2 = TempDir::new("wpol-on");
        let kc2 = Arc::new(RecordingKeychain::default());
        let mut s2 = CredentialStore::with_keychain(r2.0.clone(), kc2.clone());
        s2.save_session_token(url, "tok-plain").unwrap();
        let plain_before = fs::read(r2.0.join(CREDENTIALS_FILE)).unwrap();
        let decoy2 = r2.0.join("decoy-policy");
        block_policy(&r2.0, &decoy2);
        assert!(s2.set_keychain_encryption(true).is_err());
        assert!(!s2.policy().on);
        assert_eq!(fs::read(r2.0.join(CREDENTIALS_FILE)).unwrap(), plain_before);
        assert!(!kc2.contains(url));
        assert_eq!(s2.load_session_token(url).as_deref(), Some("tok-plain"));

        // 3. OFF -> ON with absent credentials.json: removes newly written credentials.json.
        let r3 = TempDir::new("wpol-absent");
        let kc3 = Arc::new(RecordingKeychain::default());
        let mut s3 = CredentialStore::with_keychain(r3.0.clone(), kc3);
        assert!(!r3.0.join(CREDENTIALS_FILE).exists());
        let decoy3 = r3.0.join("decoy-policy");
        block_policy(&r3.0, &decoy3);
        assert!(s3.set_keychain_encryption(true).is_err() && !s3.policy().on);
        assert!(!r3.0.join(CREDENTIALS_FILE).exists());
    }

    #[test]
    fn rejects_trailing_seps_nul_dot_and_normalized_symlink_dirs() {
        let root = TempDir::new("paths");
        fs::create_dir_all(&root.0).unwrap();
        let bads = ["", "/", "/t/", "/t\\", "/t/.", "/t\\.", "/t\0b"];
        for bad in bads {
            assert!(atomic_write_0600(Path::new(bad), b"x").is_err(), "{bad:?}");
        }
        for sfx in ["/", "\\", "/.", "\\."] {
            let p = PathBuf::from(format!("{}{sfx}", root.0.join("f").display()));
            assert!(atomic_write_0600(&p, b"x").is_err(), "{sfx:?}");
        }
        assert!(!root.0.join("f").exists() && !has_tmp_files(&root.0));
        #[cfg(unix)]
        {
            use std::ffi::OsStr;
            use std::os::unix::{ffi::OsStrExt, fs::symlink};
            let raws: &[&[u8]] = &[b"r\xff/", b"r\xff\\", b"r\xff/.", b"r\xff\0x"];
            for raw in raws {
                assert!(atomic_write_0600(&root.0.join(OsStr::from_bytes(raw)), b"x").is_err());
            }
            let (out, link) = (root.0.join("out"), root.0.join("ln"));
            fs::create_dir_all(&out).unwrap();
            symlink(&out, &link).unwrap();
            for sfx in ["/", "//", "/."] {
                let p = PathBuf::from(format!("{}{sfx}", link.display()));
                assert!(!is_real_dir(&p) && ensure_real_dir(&p).is_err(), "{sfx}");
                let err = read_regular_in_dir(&p, CREDENTIALS_FILE, 1024).unwrap_err();
                assert_eq!(err.kind(), ErrorKind::InvalidInput);
                assert!(atomic_write_0600(&p.join(CREDENTIALS_FILE), b"{}").is_err());
            }
            assert!(!out.join(CREDENTIALS_FILE).exists());
        }
    }
}
