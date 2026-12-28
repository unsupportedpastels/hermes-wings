//! Sign-ins read from the keychain as soon as the program starts.
//!
//! On macOS and Linux each read starts a helper program, and the window waits for them. Reading
//! all of them at once, before anything asks, takes that wait away. The answers are given out
//! for a moment and then wiped; a sign-in that changes meanwhile is read again.

use super::store::keychain_records;
use super::{CryptoBackend, StoredEnvelope};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    time::Duration,
};

/// The start is over by then, also on a slow computer.
const KEEP: Duration = Duration::from_secs(10);
/// Nobody has this many gateways; helper programs beyond it would only get in each other's way.
const MAX_READS: usize = 16;

type Answer = Result<String, String>;

enum Read {
    UnderWay(mpsc::Receiver<Answer>),
    Done(Answer),
}

impl Drop for Read {
    fn drop(&mut self) {
        let answer = match self {
            Self::UnderWay(rx) => rx.try_recv().ok(),
            Self::Done(answer) => Some(std::mem::replace(answer, Ok(String::new()))),
        };
        if let Some(Ok(mut secret)) = answer {
            crate::secret::wipe_string(&mut secret);
        }
    }
}

type Reads = HashMap<(String, String), Read>;

/// A keychain that already read what is needed at start.
pub struct EarlyKeychain {
    inner: Arc<dyn CryptoBackend>,
    reads: Arc<Mutex<Reads>>,
}

fn lock(reads: &Mutex<Reads>) -> MutexGuard<'_, Reads> {
    reads.lock().unwrap_or_else(PoisonError::into_inner)
}

impl EarlyKeychain {
    /// Starts reading every sign-in kept under `dir` and returns at once.
    pub fn new(inner: Arc<dyn CryptoBackend>, dir: Option<&Path>) -> Self {
        Self::keeping(inner, dir, KEEP)
    }

    fn keeping(inner: Arc<dyn CryptoBackend>, dir: Option<&Path>, keep: Duration) -> Self {
        let reads = Arc::new(Mutex::new(Reads::new()));
        let records = dir.map(keychain_records).unwrap_or_default();
        for (account, envelope) in records.into_iter().take(MAX_READS) {
            let (tx, rx) = mpsc::sync_channel(1);
            let (from, key) = (
                Arc::clone(&inner),
                (account.clone(), envelope.value.clone()),
            );
            let thread = std::thread::Builder::new().name("wings-sign-in".into());
            let read = move || _ = tx.send(from.decrypt(&account, &envelope));
            if thread.spawn(read).is_ok() {
                lock(&reads).insert(key, Read::UnderWay(rx));
            }
        }
        if !lock(&reads).is_empty() {
            let kept = Arc::clone(&reads);
            let end = move || {
                std::thread::sleep(keep);
                lock(&kept).clear();
            };
            let thread = std::thread::Builder::new().name("wings-sign-in-end".into());
            if thread.spawn(end).is_err() {
                lock(&reads).clear();
            }
        }
        Self { inner, reads }
    }

    fn forget(&self, account: &str) {
        lock(&self.reads).retain(|(known, _), _| known != account);
    }
}

impl CryptoBackend for EarlyKeychain {
    fn encrypt(&self, account: &str, plaintext: &str) -> Result<StoredEnvelope, String> {
        self.forget(account);
        self.inner.encrypt(account, plaintext)
    }

    fn decrypt(&self, account: &str, envelope: &StoredEnvelope) -> Answer {
        let key = (account.to_owned(), envelope.value.clone());
        // Waiting with the lock held is right: whoever comes next needs an answer too.
        let mut reads = lock(&self.reads);
        if let Some(read) = reads.get_mut(&key)
            && envelope.encoding == "keychain"
        {
            if let Read::UnderWay(rx) = read {
                match rx.recv() {
                    Ok(answer) => *read = Read::Done(answer),
                    Err(_) => _ = reads.remove(&key),
                }
            }
            if let Some(Read::Done(Ok(secret))) = reads.get(&key) {
                return Ok(secret.clone());
            }
            // A failure is asked again, as before: the keychain may be open by now.
            reads.remove(&key);
        }
        drop(reads);
        self.inner.decrypt(account, envelope)
    }

    fn delete(&self, account: &str) {
        self.forget(account);
        self.inner.delete(account);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{CredentialStore, RecordingKeychain, TempPath};
    use super::*;

    const URLS: [&str; 3] = [
        "https://one.example.test",
        "https://two.example.test",
        "https://three.example.test",
    ];

    fn saved(dir: &Path) -> Arc<RecordingKeychain> {
        let keychain = Arc::new(RecordingKeychain::default());
        let mut store = CredentialStore::with_keychain(dir.to_path_buf(), keychain.clone());
        store.set_keychain_encryption(true).expect("policy");
        for url in URLS {
            store.save_session_token(url, "synthetic").expect("save");
        }
        keychain
    }

    fn reads(keychain: &RecordingKeychain) -> usize {
        let calls = keychain.calls();
        calls.iter().filter(|c| c.starts_with("decrypt")).count()
    }

    fn token(dir: &Path, keychain: &Arc<EarlyKeychain>, url: &str) -> Option<String> {
        CredentialStore::with_keychain(dir.to_path_buf(), keychain.clone()).load_session_token(url)
    }

    #[test]
    fn each_sign_in_is_read_once_however_often_the_store_opens() {
        let dir = TempPath::new("cred-early");
        let os = saved(&dir.0);
        let before = reads(&os);
        let early = Arc::new(EarlyKeychain::new(os.clone(), Some(&dir.0)));
        for _ in 0..3 {
            for url in URLS {
                assert_eq!(token(&dir.0, &early, url).as_deref(), Some("synthetic"));
            }
        }
        assert_eq!(reads(&os) - before, 3);
    }

    #[test]
    fn a_changed_or_removed_sign_in_is_never_given_out_from_before() {
        let dir = TempPath::new("cred-early-change");
        let os = saved(&dir.0);
        let early = Arc::new(EarlyKeychain::new(os, Some(&dir.0)));
        let mut store = CredentialStore::with_keychain(dir.0.clone(), early.clone());
        store.save_session_token(URLS[0], "newer").expect("save");
        store.clear_url(URLS[1]).expect("clear");
        assert_eq!(token(&dir.0, &early, URLS[0]).as_deref(), Some("newer"));
        assert_eq!(token(&dir.0, &early, URLS[1]), None);
        assert_eq!(token(&dir.0, &early, URLS[2]).as_deref(), Some("synthetic"));
    }

    #[test]
    fn the_answers_do_not_stay_in_memory() {
        let dir = TempPath::new("cred-early-end");
        let os = saved(&dir.0);
        let early = EarlyKeychain::keeping(os, Some(&dir.0), Duration::ZERO);
        while !lock(&early.reads).is_empty() {
            std::thread::yield_now();
        }
    }

    #[test]
    fn without_keychain_storage_the_keychain_is_left_alone() {
        let dir = TempPath::new("cred-early-off");
        let os = Arc::new(RecordingKeychain::default());
        let mut store = CredentialStore::with_keychain(dir.0.clone(), os.clone());
        store.set_keychain_encryption(false).expect("policy");
        store.save_session_token(URLS[0], "plain").expect("save");
        let early = Arc::new(EarlyKeychain::new(os.clone(), Some(&dir.0)));
        assert_eq!(token(&dir.0, &early, URLS[0]).as_deref(), Some("plain"));
        assert!(os.calls().is_empty());
    }
}
