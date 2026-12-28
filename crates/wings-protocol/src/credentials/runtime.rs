//! Process-local runtime credential bridge and async OAuth refresh.

use super::{
    CredentialStore, CryptoBackend, NativeTokenSet, REFRESH_TIMEOUT, StoredRecord, account_key,
    crypto::default_keychain, is_valid_token, normalize_base_url, now_unix_secs,
    os_keychain_denied,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, OnceLock, Weak},
};

mod account;
pub(crate) use account::{oauth_account, same_account};

const MAX_REFRESH_BODY_BYTES: usize = 64 * 1024;
const MAX_SUPERSEDED_KEYS: usize = 64;
const UNSET_STORE_DIR_ERR: &str =
    "runtime OAuth store directory unset; refreshed tokens not persisted";

// --- Process-local runtime bridge between signin / CredentialStore / transport ---

#[derive(Default)]
struct RuntimeState {
    minted: HashMap<String, NativeTokenSet>,
    minted_aliases: HashMap<String, Vec<String>>,
    records: HashMap<String, StoredRecord>,
    superseded: HashMap<String, Vec<String>>,
    epochs: HashMap<String, u64>,
    next_epoch: u64,
    refresh_locks: HashMap<String, Weak<tokio::sync::Mutex<()>>>,
    store_dir: Option<PathBuf>,
}

fn push_alias(map: &mut HashMap<String, Vec<String>>, base: &str, access_token: &str) {
    if !is_valid_token(access_token) {
        return;
    }
    let key = account_key(access_token);
    let list = map.entry(base.to_owned()).or_default();
    if !list.iter().any(|k| k == &key) {
        if list.len() >= MAX_SUPERSEDED_KEYS {
            list.remove(1);
        }
        list.push(key);
    }
}

fn has_alias(map: &HashMap<String, Vec<String>>, base: &str, access_token: &str) -> bool {
    is_valid_token(access_token)
        && map.get(base).is_some_and(|list| {
            let key = account_key(access_token);
            list.iter().any(|k| k == &key)
        })
}

impl RuntimeState {
    fn epoch(&self, base: &str) -> u64 {
        self.epochs.get(base).copied().unwrap_or(0)
    }

    fn bump_epoch(&mut self, base: &str) {
        self.next_epoch = self.next_epoch.wrapping_add(1);
        self.epochs.insert(base.to_owned(), self.next_epoch);
        self.superseded.remove(base);
    }

    fn sync_record(&mut self, base: &str, record: &StoredRecord) {
        if self.records.get(base).and_then(|r| r.oauth.as_ref()) != record.oauth.as_ref() {
            self.bump_epoch(base);
        }
        self.records.insert(base.to_owned(), record.clone());
    }

    fn matches_minted(&self, base: &str, access_token: &str) -> bool {
        self.minted.get(base).is_some_and(|t| {
            t.access_token == access_token || has_alias(&self.minted_aliases, base, access_token)
        })
    }

    fn refresh_lock(&mut self, base: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.refresh_locks.retain(|_, w| w.strong_count() > 0);
        if let Some(lock) = self.refresh_locks.get(base).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        self.refresh_locks
            .insert(base.to_owned(), Arc::downgrade(&lock));
        lock
    }
}

fn runtime() -> &'static Mutex<RuntimeState> {
    static STATE: OnceLock<Mutex<RuntimeState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(RuntimeState::default()))
}

/// Record a freshly minted OAuth token set in memory so the UI owner can persist it on commit.
pub fn cache_minted_grant(url: &str, tokens: NativeTokenSet) {
    let base = normalize_base_url(url);
    if let Ok(mut guard) = runtime().lock() {
        guard.minted_aliases.remove(&base);
        guard.minted.insert(base, tokens);
    }
}

/// Consume the minted OAuth token set matching `url` and `access_token`, returning
/// the current rotated grant when `access_token` was already superseded, else bearer-only.
pub fn take_minted_grant(url: &str, access_token: &str) -> NativeTokenSet {
    let base = normalize_base_url(url);
    if let Ok(mut guard) = runtime().lock() {
        if guard.matches_minted(&base, access_token) {
            guard.minted_aliases.remove(&base);
            return guard.minted.remove(&base).unwrap();
        }
        if has_alias(&guard.superseded, &base, access_token)
            && let Some(current) = guard.records.get(&base).and_then(|r| r.oauth.clone())
        {
            return current;
        }
    }
    NativeTokenSet {
        access_token: access_token.to_owned(),
        ..Default::default()
    }
}

/// Configure the directory where rotated OAuth tokens are persisted after refresh.
pub fn set_runtime_store_dir(dir: Option<PathBuf>) {
    if let Ok(mut guard) = runtime().lock() {
        guard.store_dir = dir;
    }
}

pub fn sync_runtime_record(url: &str, record: &StoredRecord) {
    let base = normalize_base_url(url);
    let mut changed = false;
    if let Ok(mut guard) = runtime().lock() {
        let before = guard.records.get(&base).cloned();
        guard.sync_record(&base, record);
        changed =
            before.as_ref() != Some(record) && !account::only_renewed(before.as_ref(), record);
    }
    if changed {
        crate::http_proxy::clear_conditional_cache_for_origin(&base);
    }
}

pub(super) fn clear_runtime_oauth(base: &str, record: &StoredRecord) {
    if let Ok(mut guard) = runtime().lock() {
        guard.minted.remove(base);
        guard.minted_aliases.remove(base);
        guard.sync_record(base, record);
    }
    crate::http_proxy::clear_conditional_cache_for_origin(base);
}

pub(super) fn runtime_session_token(base: &str) -> Option<String> {
    runtime()
        .lock()
        .ok()
        .and_then(|g| g.records.get(base).and_then(|r| r.session_token.clone()))
}

/// Restore only the runtime session token for `base`, leaving any runtime
/// OAuth grant (an in-progress sign-in) alone.
pub(super) fn set_runtime_session_token(base: &str, token: Option<String>) {
    if let Ok(mut guard) = runtime().lock() {
        match token {
            Some(t) => {
                guard
                    .records
                    .entry(base.to_owned())
                    .or_default()
                    .session_token = Some(t)
            }
            None => {
                let empty = guard.records.get_mut(base).is_some_and(|r| {
                    r.session_token = None;
                    *r == StoredRecord::default()
                });
                if empty {
                    guard.records.remove(base);
                }
            }
        }
    }
    crate::http_proxy::clear_conditional_cache_for_origin(base);
}

pub fn clear_runtime_record(url: &str) {
    let base = normalize_base_url(url);
    if let Ok(mut guard) = runtime().lock() {
        guard.bump_epoch(&base);
        guard.records.remove(&base);
        guard.minted.remove(&base);
        guard.minted_aliases.remove(&base);
    }
    crate::http_proxy::clear_conditional_cache_for_origin(&base);
}

pub fn runtime_headers(url: &str) -> Vec<(String, String)> {
    let base = normalize_base_url(url);
    runtime()
        .lock()
        .ok()
        .and_then(|g| g.records.get(&base).map(|r| r.headers.clone()))
        .unwrap_or_default()
}

pub fn runtime_oauth(url: &str) -> Option<NativeTokenSet> {
    let base = normalize_base_url(url);
    runtime()
        .lock()
        .ok()
        .and_then(|g| g.records.get(&base).and_then(|r| r.oauth.clone()))
}

#[derive(Debug, Eq, PartialEq)]
pub enum RefreshError {
    AuthRejected,
    Transport(String),
}

/// Exchange a native OAuth refresh token via `POST {base_url}/auth/native/refresh`.
pub async fn refresh_native_token_async(
    base_url: &str,
    refresh_token: &str,
    headers: &[(String, String)],
) -> Result<NativeTokenSet, RefreshError> {
    if !is_valid_token(refresh_token) {
        return Err(RefreshError::AuthRejected);
    }
    let (mut url, is_http) = crate::http_proxy::validate_gateway_base(&crate::api::Connection {
        url: base_url.to_owned(),
        ..Default::default()
    })
    .map_err(|_| RefreshError::Transport("Invalid gateway URL for refresh".into()))?;
    let prefix = url.path().trim_end_matches('/').to_owned();
    url.set_path(&format!("{prefix}/auth/native/refresh"));
    let mut builder = crate::http_proxy::pin_localhost_loopback(reqwest::Client::builder())
        .user_agent(crate::http_proxy::WINGS_USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REFRESH_TIMEOUT);
    if is_http {
        builder = builder.no_proxy();
    }
    let client = builder
        .build()
        .map_err(|_| RefreshError::Transport("Cannot initialize HTTPS for refresh".into()))?;
    let mut req = client
        .post(url)
        .json(&json!({ "refresh_token": refresh_token }));
    for (k, v) in headers {
        if crate::http_proxy::is_reserved_runtime_header(k)
            || k.eq_ignore_ascii_case("cookie")
            || k.eq_ignore_ascii_case("content-type")
        {
            continue;
        }
        if let (Ok(name), Ok(mut val)) = (
            reqwest::header::HeaderName::from_bytes(k.as_bytes()),
            reqwest::header::HeaderValue::from_str(v),
        ) {
            val.set_sensitive(true);
            req = req.header(name, val);
        }
    }
    let mut response = req.send().await.map_err(|_| {
        RefreshError::Transport("Could not reach gateway to refresh sign-in".into())
    })?;
    let status = response.status().as_u16();
    if matches!(status, 400 | 401 | 403) {
        return Err(RefreshError::AuthRejected);
    }
    if !response.status().is_success() {
        return Err(RefreshError::Transport(format!(
            "Refresh failed with HTTP {status}"
        )));
    }
    let invalid = || RefreshError::Transport("Invalid refresh response".into());
    let login = super::login_id_header(response.headers());
    if response
        .content_length()
        .is_some_and(|n| n > MAX_REFRESH_BODY_BYTES as u64)
    {
        return Err(invalid());
    }
    let mut raw = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| invalid())? {
        if raw.len().saturating_add(chunk.len()) > MAX_REFRESH_BODY_BYTES {
            return Err(invalid());
        }
        raw.extend_from_slice(&chunk);
    }
    let mut body: Value = serde_json::from_slice(&raw).map_err(|_| invalid())?;
    super::name_login(&mut body, login);
    NativeTokenSet::from_gateway_response(&body).map_err(RefreshError::Transport)
}

enum RefreshTarget {
    Record(Option<PathBuf>),
    Minted,
}

struct RefreshSnapshot {
    tokens: Option<NativeTokenSet>,
    headers: Vec<(String, String)>,
    target: RefreshTarget,
    epoch: u64,
}

fn read_refresh_snapshot(base: &str, current_bearer: &str) -> Option<RefreshSnapshot> {
    runtime().lock().ok().map(|g| {
        let rec = g.records.get(base);
        let (tokens, target) =
            if is_valid_token(current_bearer) && g.matches_minted(base, current_bearer) {
                (g.minted.get(base).cloned(), RefreshTarget::Minted)
            } else {
                (
                    rec.and_then(|r| r.oauth.clone()),
                    RefreshTarget::Record(g.store_dir.clone()),
                )
            };
        RefreshSnapshot {
            tokens,
            headers: rec.map(|r| r.headers.clone()).unwrap_or_default(),
            target,
            epoch: g.epoch(base),
        }
    })
}

fn reuse_if_fresh(
    tokens: &NativeTokenSet,
    current_bearer: &str,
    force_refresh: bool,
) -> Option<Option<String>> {
    let rejected_current = current_bearer.is_empty() || tokens.access_token == current_bearer;
    let forced = force_refresh && rejected_current;
    if !forced && !tokens.needs_refresh(now_unix_secs()) {
        return Some(
            (is_valid_token(&tokens.access_token) && tokens.access_token != current_bearer)
                .then(|| tokens.access_token.clone()),
        );
    }
    None
}

/// Ensure a valid access token for `base_url` before dialing or after a 401/403 rejection.
/// Refreshes run one at a time per URL and never overwrite a cleared or replaced sign-in.
/// Persists a rotated refresh token at once; a failed write is logged without secrets and the grant
/// stays in memory for this session.
pub async fn ensure_fresh_bearer(
    base_url: &str,
    current_bearer: &str,
    force_refresh: bool,
) -> Result<Option<String>, RefreshError> {
    let base = normalize_base_url(base_url);
    if !force_refresh {
        let Some(RefreshSnapshot {
            tokens: Some(tokens),
            ..
        }) = read_refresh_snapshot(&base, current_bearer)
        else {
            return Ok(None);
        };
        if let Some(reused) = reuse_if_fresh(&tokens, current_bearer, false) {
            return Ok(reused);
        }
    }
    let lock = match runtime().lock() {
        Ok(mut g) => g.refresh_lock(&base),
        Err(_) => return Ok(None),
    };
    let _flight = lock.lock().await;
    let Some(RefreshSnapshot {
        tokens: Some(tokens),
        headers,
        target,
        epoch,
    }) = read_refresh_snapshot(&base, current_bearer)
    else {
        return Ok(None);
    };
    if let Some(reused) = reuse_if_fresh(&tokens, current_bearer, force_refresh) {
        return Ok(reused);
    }
    if let Some(renewed) = super::cloud_renew::renew(&base, &tokens).await {
        return renewed.map(Some);
    }
    if !is_valid_token(&tokens.refresh_token) {
        let rejected_current = current_bearer.is_empty() || tokens.access_token == current_bearer;
        return if force_refresh && rejected_current {
            Err(RefreshError::AuthRejected)
        } else if tokens.expires_at <= 0
            && is_valid_token(&tokens.access_token)
            && tokens.access_token != current_bearer
        {
            Ok(Some(tokens.access_token))
        } else {
            Ok(None)
        };
    }
    refresh_and_persist_checked(&base, tokens, &headers, target, epoch, log_persist_error)
        .await
        .map(Some)
}

/// Serializes credential persistence and epoch-checked runtime updates.
/// Lock order: `refresh_lock` -> `persist_lock` -> `runtime`; never hold
/// `runtime` across store I/O or re-enter (use `*_unlocked` helpers).
pub(super) fn persist_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Lock [`persist_lock`], recovering from mutex poisoning without panicking.
pub(super) fn lock_persist() -> MutexGuard<'static, ()> {
    persist_lock().lock().unwrap_or_else(|e| e.into_inner())
}

fn save_oauth_unlocked(
    disk: &mut CredentialStore,
    base: &str,
    rotated: NativeTokenSet,
) -> Result<(), String> {
    disk.save_oauth_checked_unlocked(base, rotated)
        .map_err(|failure| {
            if failure.keychain_written {
                format!(
                    "{} (keychain updated; envelope file unchanged)",
                    failure.message
                )
            } else {
                failure.message
            }
        })
}

#[cfg(test)]
fn save_refreshed_oauth(
    disk: &mut CredentialStore,
    base: &str,
    rotated: NativeTokenSet,
) -> Result<(), String> {
    let _guard = lock_persist();
    save_oauth_unlocked(disk, base, rotated)
}

fn is_current_epoch(base: &str, expected_epoch: u64) -> bool {
    runtime()
        .lock()
        .is_ok_and(|g| g.epoch(base) == expected_epoch)
}

fn save_refreshed_oauth_if_current(
    dir: PathBuf,
    base: &str,
    rotated: NativeTokenSet,
    expected_epoch: u64,
) -> Result<(), String> {
    save_refreshed_with(dir, default_keychain(), base, rotated, expected_epoch)
}

fn save_refreshed_with(
    dir: PathBuf,
    keychain: Arc<dyn CryptoBackend>,
    base: &str,
    rotated: NativeTokenSet,
    expected_epoch: u64,
) -> Result<(), String> {
    let _guard = lock_persist();
    if !is_current_epoch(base, expected_epoch) {
        return Ok(());
    }
    let mut disk = CredentialStore::with_keychain_unlocked(dir, keychain);
    if !is_current_epoch(base, expected_epoch) {
        return Ok(());
    }
    save_oauth_unlocked(&mut disk, base, rotated)
}

fn persist_refreshed_oauth(
    store_dir: Option<PathBuf>,
    base: &str,
    rotated: NativeTokenSet,
    expected_epoch: u64,
    keychain_denied: bool,
    on_save_err: impl FnOnce(&str),
) {
    match store_dir {
        Some(dir) => {
            if let Err(err) = save_refreshed_oauth_if_current(dir, base, rotated, expected_epoch) {
                on_save_err(&err);
            }
        }
        None if !keychain_denied => on_save_err(UNSET_STORE_DIR_ERR),
        None => {}
    }
}

fn log_persist_error(err: &str) {
    eprintln!(
        "hermes-wings: failed to persist refreshed OAuth credentials (kept in memory for this session): {err}"
    );
}

#[cfg(test)]
async fn refresh_and_persist(
    base: &str,
    tokens: NativeTokenSet,
    headers: &[(String, String)],
    store_dir: Option<PathBuf>,
    on_save_err: impl FnOnce(&str),
) -> Result<String, RefreshError> {
    let epoch = runtime().lock().map(|g| g.epoch(base)).unwrap_or(0);
    let target = RefreshTarget::Record(store_dir);
    refresh_and_persist_checked(base, tokens, headers, target, epoch, on_save_err).await
}

async fn refresh_and_persist_checked(
    base: &str,
    tokens: NativeTokenSet,
    headers: &[(String, String)],
    target: RefreshTarget,
    expected_epoch: u64,
    on_save_err: impl FnOnce(&str),
) -> Result<String, RefreshError> {
    let mut rotated = refresh_native_token_async(base, &tokens.refresh_token, headers).await?;
    rotated.trust_as_issued_at(now_unix_secs());
    rotated.continue_from(&tokens);
    let new_access = rotated.access_token.clone();
    let mut persist = None;
    if let Ok(mut g) = runtime().lock() {
        let same_epoch = g.epoch(base) == expected_epoch;
        let rotated_access = new_access != tokens.access_token;
        let promoted = |g: &RuntimeState| {
            !g.minted.contains_key(base)
                && g.records.get(base).and_then(|r| r.oauth.as_ref()) == Some(&tokens)
        };
        let commit = match target {
            RefreshTarget::Minted if same_epoch && g.minted.get(base) == Some(&tokens) => {
                if rotated_access {
                    push_alias(&mut g.minted_aliases, base, &tokens.access_token);
                }
                g.minted.insert(base.to_owned(), rotated);
                return Ok(new_access);
            }
            RefreshTarget::Minted if promoted(&g) => (g.store_dir.clone(), g.epoch(base)),
            RefreshTarget::Record(store_dir) if same_epoch => (store_dir, expected_epoch),
            _ => {
                return Err(RefreshError::Transport(
                    "Sign-in changed while refreshing".into(),
                ));
            }
        };
        if rotated_access {
            push_alias(&mut g.superseded, base, &tokens.access_token);
        }
        g.records.entry(base.to_owned()).or_default().oauth = Some(rotated.clone());
        persist = Some(commit);
    }
    if let Some((store_dir, commit_epoch)) = persist {
        let denied = os_keychain_denied();
        persist_refreshed_oauth(store_dir, base, rotated, commit_epoch, denied, on_save_err);
    }
    Ok(new_access)
}

#[cfg(test)]
mod tests {
    use super::{super::TempPath, *};
    use crate::credentials::RecordingKeychain;
    use std::fs;
    use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, atomic::AtomicUsize, atomic::Ordering, mpsc};
    use std::thread::{JoinHandle, sleep, spawn};
    use std::time::{Duration, Instant};

    pub(super) type Gated = (
        String,
        mpsc::Receiver<String>,
        mpsc::Sender<()>,
        Arc<AtomicUsize>,
        JoinHandle<()>,
    );

    pub(super) const FUT: i64 = 2_500_000_000;

    pub(super) fn read_http_req(s: &mut TcpStream) -> String {
        let (mut r, mut req) = (BufReader::new(s), String::new());
        while !req.ends_with("\r\n\r\n") {
            r.read_line(&mut req).unwrap();
        }
        let cl = |l: &str| {
            l.to_ascii_lowercase()
                .strip_prefix("content-length: ")?
                .parse()
                .ok()
        };
        let mut body = vec![0; req.lines().find_map(cl).unwrap_or(0)];
        r.read_exact(&mut body).unwrap();
        req.push_str(&String::from_utf8_lossy(&body));
        req
    }

    pub(super) fn run_rt<F: std::future::Future>(workers: usize, fut: F) -> F::Output {
        let mut b = tokio::runtime::Builder::new_multi_thread();
        b.worker_threads(workers)
            .enable_all()
            .build()
            .unwrap()
            .block_on(fut)
    }

    pub(super) fn write_http_json(s: &mut TcpStream, body: &str, send_body: bool) {
        let h = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length:";
        let _ = write!(s, "{h} {}\r\nConnection: close\r\n\r\n", body.len());
        if send_body {
            let _ = s.write_all(body.as_bytes());
        }
    }

    pub(super) fn tok(a: &str, r: &str, expires_at: i64, u: &str) -> NativeTokenSet {
        let mut t = NativeTokenSet::default();
        (t.access_token, t.refresh_token, t.expires_at) = (a.into(), r.into(), expires_at);
        (t.provider, t.user_id) = ("nous".into(), u.into());
        t
    }

    pub(super) fn rec_with(oauth: NativeTokenSet, headers: Vec<(String, String)>) -> StoredRecord {
        let mut r = StoredRecord::default();
        (r.oauth, r.headers) = (Some(oauth), headers);
        r
    }

    pub(super) fn ok_json(a: &str, r: &str) -> String {
        format!(r#"{{"access_token":"{a}","refresh_token":"{r}","expires_at":{FUT}}}"#)
    }

    #[test]
    fn ensure_fresh_bearer_returns_cached_rotated_access_token() {
        let u = "https://cached-refresh.example.test";
        sync_runtime_record(
            u,
            &rec_with(tok("fresh-acc", "ref", FUT, "u-cache"), vec![]),
        );
        run_rt(1, async {
            let a = ensure_fresh_bearer(u, "stale-acc", false).await;
            let b = ensure_fresh_bearer(u, "fresh-acc", false).await;
            assert_eq!((a, b), (Ok(Some("fresh-acc".into())), Ok(None)));
        });
        clear_runtime_record(u);
    }

    #[test]
    fn refresh_and_persist_surfaces_save_error_and_keeps_in_memory_grant() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let body = ok_json("rotated-access-sample", "rotated-refresh-sample");
        let server = spawn(move || {
            let mut s = l.accept().unwrap().0;
            let _ = read_http_req(&mut s);
            write_http_json(&mut s, &body, true);
        });
        let blocker = TempPath::new("save-block");
        fs::write(&blocker.0, b"not-a-directory").unwrap();
        let expired = tok("old-access-sample", "old-refresh-sample", 10, "u-save");
        let mut reported = None;
        let fut = refresh_and_persist(&base, expired, &[], Some(blocker.0.clone()), |err| {
            reported = Some(err.to_owned());
        });
        let result = run_rt(1, fut);
        server.join().unwrap();
        let (ra, rr) = ("rotated-access-sample", "rotated-refresh-sample");
        let want = tok(ra, rr, FUT, "u-save");
        assert_eq!(result.as_deref(), Ok(ra));
        assert_eq!(runtime_oauth(&base), Some(want));
        let msg = reported.expect("save error should be reported");
        assert!(!msg.is_empty());
        for s in [ra, rr, "old-refresh-sample"] {
            assert!(!msg.contains(s), "error leaked secret: {msg}");
        }
        clear_runtime_record(&base);
    }

    #[test]
    fn save_refreshed_oauth_surfaces_keychain_error_without_leaking_secrets() {
        let dir = TempPath::new("kc-save");
        let kc = Arc::new(RecordingKeychain::failing());
        let mut store = CredentialStore::with_keychain(dir.0.clone(), kc);
        store.policy.on = true;
        let t = tok("kc-access-sample", "kc-refresh-sample", FUT, "u-kc");
        let err = save_refreshed_oauth(&mut store, "https://kc-fail.example.test", t)
            .expect_err("keychain failure should return Err");
        assert!(
            !err.is_empty()
                && !err.contains("kc-access-sample")
                && !err.contains("kc-refresh-sample")
        );
    }

    pub(super) fn spawn_gated_refresh(resp_body: String) -> Gated {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let ((stx, srx), (rtx, rrx)) = (mpsc::channel(), mpsc::channel());
        let hits = Arc::new(AtomicUsize::new(0));
        let hc = Arc::clone(&hits);
        let handle = spawn(move || {
            l.set_nonblocking(true).expect("nonblocking test listener");
            let (deadline, mut released) = (Instant::now() + Duration::from_secs(5), false);
            while Instant::now() < deadline {
                match l.accept() {
                    Ok((mut s, _)) => {
                        s.set_nonblocking(false).unwrap();
                        let req = read_http_req(&mut s);
                        if hc.fetch_add(1, Ordering::SeqCst) == 0 {
                            let _ = stx.send(req);
                            let _ = rrx.recv();
                            released = true;
                        }
                        write_http_json(&mut s, &resp_body, true);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock && !released => {
                        sleep(Duration::from_millis(5))
                    }
                    Err(_) => break,
                }
            }
        });
        (base, srx, rtx, hits, handle)
    }

    #[test]
    fn ensure_fresh_bearer_dedups_concurrent_and_late_forced_refreshes_and_strips_reserved_headers()
    {
        let (base, srx, rtx, hits, server) =
            spawn_gated_refresh(ok_json("rot-access-once", "rot-refresh-once"));
        let hdrs = vec![
            ("Authorization".into(), "Bearer leaked-stale".into()),
            ("Content-Type".into(), "text/plain".into()),
            ("CF-Access-Client-Id".into(), "cid-kept".into()),
        ];
        let old = tok("old-access-once", "old-refresh-once", 10, "u-dedup");
        sync_runtime_record(&base, &rec_with(old, hdrs));
        let (r1, r2, seen) = run_rt(2, async {
            let (b1, b2) = (base.clone(), format!("{base}/"));
            let t1 =
                tokio::spawn(
                    async move { ensure_fresh_bearer(&b1, "old-access-once", false).await },
                );
            let seen = srx.recv().unwrap();
            let t2 =
                tokio::spawn(
                    async move { ensure_fresh_bearer(&b2, "old-access-once", true).await },
                );
            tokio::time::sleep(Duration::from_millis(30)).await;
            let _ = rtx.send(());
            (t1.await.unwrap(), t2.await.unwrap(), seen)
        });
        server.join().unwrap();
        let want = Ok(Some("rot-access-once".into()));
        assert_eq!((&r1, &r2, hits.load(Ordering::SeqCst)), (&want, &want, 1));
        let lo = seen.to_ascii_lowercase();
        assert!(!lo.contains("leaked-stale") && !lo.contains("text/plain"));
        assert!(lo.contains("cf-access-client-id: cid-kept"));
        run_rt(1, async {
            assert_eq!(
                ensure_fresh_bearer(&base, "old-access-once", true).await,
                want
            );
            for bad in ["", "   ", "rt\r\n"] {
                let err = refresh_native_token_async(&base, bad, &[]).await;
                assert_eq!(err, Err(RefreshError::AuthRejected));
            }
        });
        clear_runtime_record(&base);
    }

    include!("runtime_clear_tests.rs");
}

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod runtime_tests;
