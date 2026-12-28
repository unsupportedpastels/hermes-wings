use super::tests::{
    FUT, ok_json, read_http_req, rec_with, run_rt, spawn_gated_refresh, tok, write_http_json,
};
use super::*;
use crate::credentials::{
    CREDENTIALS_FILE, POLICY_FILE, RecordingKeychain, StoreDirGuard, StoredEnvelope, TempPath,
};
use std::{
    fs,
    io::Write,
    net::TcpListener,
    sync::{
        Barrier,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

fn spawn_one_refresh(body: &'static str) -> (String, std::thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let req = read_http_req(&mut s);
        write_http_json(&mut s, body, true);
        req
    });
    (base, handle)
}

#[test]
fn corrupt_or_unreadable_files_skip_migration_and_abort_refresh_save() {
    let dir = TempPath::new("corrupt-rt");
    fs::create_dir_all(&dir.0).unwrap();
    let (cred, pol) = (dir.0.join(CREDENTIALS_FILE), dir.0.join(POLICY_FILE));
    let url = "https://corrupt-rt.example.test";
    let kc = Arc::new(RecordingKeychain::default());
    fs::write(&cred, b"{corrupt").unwrap();
    let mut s = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert!(!s.policy().migrated && !pol.exists() && kc.calls().is_empty());
    let tok = || NativeTokenSet {
        access_token: "rot-acc".into(),
        ..Default::default()
    };
    assert!(save_refreshed_oauth(&mut s, url, tok()).is_err());
    assert_eq!(fs::read(&cred).unwrap(), b"{corrupt");
    let rec = serde_json::to_string(&StoredRecord {
        session_token: Some("keep".into()),
        ..Default::default()
    })
    .unwrap();
    let env = kc.seed(url, &rec);
    let raw_map = serde_json::to_vec(&HashMap::from([(url.to_owned(), env.clone())])).unwrap();
    fs::write(&cred, &raw_map).unwrap();
    fs::write(&pol, b"{bad").unwrap();
    let s2 = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    assert!(!s2.policy().on && kc.calls().is_empty());
    assert_eq!(fs::read(&pol).unwrap(), b"{bad");
    let kept: HashMap<String, StoredEnvelope> =
        serde_json::from_slice(&fs::read(&cred).unwrap()).unwrap();
    assert_eq!(kept[url], env);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        s.policy.on = true;
        fs::set_permissions(&cred, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&cred).is_err() {
            assert!(save_refreshed_oauth(&mut s, url, tok()).is_err());
            assert!(kc.calls().is_empty());
        }
        fs::set_permissions(&cred, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read(&cred).unwrap(), raw_map);
    }
}

#[test]
fn refresh_native_token_bounds_response_body_to_64kib() {
    let p = r#"{"access_token":"ok-acc","refresh_token":"ok-ref","expires_at":2500000000,"p":""#;
    let pad = MAX_REFRESH_BODY_BYTES - p.len() - 2;
    let exact = format!("{p}{}\"}}", "a".repeat(pad));
    let over = format!("{p}{}\"}}", "a".repeat(pad + 1));
    assert_eq!(exact.len(), MAX_REFRESH_BODY_BYTES);
    run_rt(1, async {
        for (mode, body, ok) in [(0, exact, true), (1, over.clone(), false), (2, over, false)] {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", l.local_addr().unwrap());
            let srv = std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                let _ = read_http_req(&mut s);
                if mode < 2 {
                    write_http_json(&mut s, &body, mode == 0);
                } else {
                    let h = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                    let _ = s.write_all(h.as_bytes());
                    for c in body.as_bytes().chunks(4096) {
                        let _ = write!(s, "{:x}\r\n", c.len());
                        let _ = s.write_all(c).and_then(|()| s.write_all(b"\r\n"));
                    }
                    let _ = s.write_all(b"0\r\n\r\n");
                }
            });
            let res = refresh_native_token_async(&base, "valid-refresh", &[]).await;
            srv.join().unwrap();
            let want = if ok {
                Ok("ok-acc".into())
            } else {
                Err(RefreshError::Transport("Invalid refresh response".into()))
            };
            assert_eq!(res.map(|t| t.access_token), want, "m={mode}");
        }
    });
}

#[test]
fn refresh_omitting_or_blanking_refresh_token_preserves_existing() {
    let dir = TempPath::new("ref-preserve");
    let _guard = StoreDirGuard::set(Some(dir.0.clone()));
    for (body, next_acc) in [
        (
            r#"{"access_token":"acc-no-rt","expires_at":2500000000}"#,
            "acc-no-rt",
        ),
        (
            r#"{"access_token":"acc-empty-rt","refresh_token":"","expires_at":2500000001}"#,
            "acc-empty-rt",
        ),
    ] {
        let (base, srv) = spawn_one_refresh(body);
        let mut store = CredentialStore::open_dir(dir.0.clone());
        store
            .save_oauth(&base, tok("acc-old", "ref-keep", 10, "u-keep"))
            .unwrap();
        store.save_session_token(&base, "sess-keep").unwrap();
        store
            .save_headers(&base, vec![("X-Keep".into(), "yes".into())])
            .unwrap();
        let got = run_rt(1, ensure_fresh_bearer(&base, "acc-old", false)).unwrap();
        srv.join().unwrap();
        assert_eq!(got.as_deref(), Some(next_acc));
        let reloaded = CredentialStore::open_dir(dir.0.clone());
        let saved = reloaded.load_oauth(&base).unwrap();
        assert_eq!(saved.access_token, next_acc);
        assert_eq!(saved.refresh_token, "ref-keep");
        assert_eq!(
            (saved.provider.as_str(), saved.user_id.as_str()),
            ("nous", "u-keep")
        );
        assert_eq!(
            reloaded.load_session_token(&base).as_deref(),
            Some("sess-keep")
        );
        assert_eq!(
            reloaded.load_headers(&base),
            vec![("X-Keep".into(), "yes".into())]
        );
        clear_runtime_record(&base);
    }
}

#[test]
fn persist_refreshed_oauth_reports_unset_store_dir_only_when_not_denied() {
    let url = "https://unset-dir.example.test";
    let grant = tok(
        "acc-secret-sample",
        "ref-secret-sample",
        2_500_000_000,
        "u1",
    );
    let mut reported = None;
    persist_refreshed_oauth(None, url, grant.clone(), 0, false, |err| {
        reported = Some(err.to_owned());
    });
    let msg = reported.expect("expected error when store_dir is unset");
    assert_eq!(msg, UNSET_STORE_DIR_ERR);
    assert!(!msg.contains("acc-secret-sample") && !msg.contains("ref-secret-sample"));

    persist_refreshed_oauth(None, url, grant, 0, true, |err| {
        panic!("unexpected persist error while keychain denied: {err}");
    });

    let (base, srv) = spawn_one_refresh(
        r#"{"access_token":"acc-mem","refresh_token":"ref-mem","expires_at":2500000000}"#,
    );
    let res = run_rt(
        1,
        refresh_and_persist(&base, tok("acc-0", "ref-0", 10, "u-m"), &[], None, |err| {
            panic!("unexpected error under cfg(test): {err}");
        }),
    );
    srv.join().unwrap();
    assert_eq!(res.as_deref(), Ok("acc-mem"));
    assert_eq!(runtime_oauth(&base).unwrap().refresh_token, "ref-mem");
    clear_runtime_record(&base);
}

#[test]
fn save_refreshed_oauth_if_current_skips_stale_epoch_after_clear_or_relogin() {
    let dir = TempPath::new("stale-epoch");
    let base = "https://stale-epoch.example.test";
    let initial = tok("acc-1", "ref-1", 10, "u-1");
    sync_runtime_record(base, &rec_with(initial, vec![]));
    let epoch = runtime().lock().unwrap().epoch(base);
    clear_runtime_record(base);
    let zombie = tok("acc-zombie", "ref-zombie", 2_500_000_000, "u-1");
    assert!(save_refreshed_oauth_if_current(dir.0.clone(), base, zombie.clone(), epoch).is_ok());
    assert!(runtime_oauth(base).is_none());
    assert!(
        CredentialStore::open_dir(dir.0.clone())
            .load_oauth(base)
            .is_none()
    );

    let newer = tok("acc-new", "ref-new", 2_600_000_000, "u-2");
    let mut store = CredentialStore::open_dir(dir.0.clone());
    store.save_oauth(base, newer.clone()).unwrap();
    assert!(save_refreshed_oauth_if_current(dir.0.clone(), base, zombie, epoch).is_ok());
    assert_eq!(
        CredentialStore::open_dir(dir.0.clone()).load_oauth(base),
        Some(newer)
    );
    clear_runtime_record(base);
}

#[test]
fn take_minted_grant_preserves_rotated_grant_for_superseded_access_token() {
    let dir = TempPath::new("superseded");
    let (base, srv) = spawn_one_refresh(
        r#"{"access_token":"acc-2","refresh_token":"ref-2","expires_at":2500000000}"#,
    );
    let mut store = CredentialStore::open_dir(dir.0.clone());
    let initial = tok("acc-1", "ref-1", 10, "u-sup");
    store.save_oauth(&base, initial.clone()).unwrap();
    let res = run_rt(
        1,
        refresh_and_persist(&base, initial, &[], Some(dir.0.clone()), |_| {}),
    );
    srv.join().unwrap();
    assert_eq!(res.as_deref(), Ok("acc-2"));

    // Stale Connection.token (acc-1) passed on reconnect must not wipe ref-2.
    let kept = take_minted_grant(&base, "acc-1");
    assert_eq!(
        (kept.access_token.as_str(), kept.refresh_token.as_str()),
        ("acc-2", "ref-2")
    );
    let manual = take_minted_grant(&base, "manual-token");
    assert_eq!(
        (manual.access_token.as_str(), manual.refresh_token.as_str()),
        ("manual-token", "")
    );

    // Fresh minted grant still takes precedence.
    let fresh = tok("acc-3", "ref-3", 2_700_000_000, "u-fresh");
    cache_minted_grant(&base, fresh.clone());
    assert_eq!(take_minted_grant(&base, "acc-3"), fresh);

    // Sign-out clears superseded history.
    clear_runtime_record(&base);
    let after_clear = take_minted_grant(&base, "acc-1");
    assert_eq!(
        (
            after_clear.access_token.as_str(),
            after_clear.refresh_token.as_str()
        ),
        ("acc-1", "")
    );
}

#[derive(Default)]
struct SharedHookState {
    inner: RecordingKeychain,
    events: Mutex<Vec<String>>,
}

impl SharedHookState {
    fn tagged(self: &Arc<Self>, tag: &'static str) -> Arc<TaggedKeychain> {
        Arc::new(TaggedKeychain {
            tag,
            shared: Arc::clone(self),
            hooks: Mutex::new(HashMap::new()),
        })
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
}

type HookGate = (mpsc::Sender<()>, mpsc::Receiver<()>);

struct TaggedKeychain {
    tag: &'static str,
    shared: Arc<SharedHookState>,
    hooks: Mutex<HashMap<&'static str, HookGate>>,
}

impl TaggedKeychain {
    fn arm(&self, op: &'static str) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        self.hooks
            .lock()
            .unwrap()
            .insert(op, (entered_tx, release_rx));
        (entered_rx, release_tx)
    }

    fn with_hook<T>(&self, op: &str, f: impl FnOnce() -> T) -> T {
        self.shared
            .events
            .lock()
            .unwrap()
            .push(format!("{}:{op}:start", self.tag));
        let hook = self.hooks.lock().unwrap().remove(op);
        if let Some((entered, release)) = hook {
            let _ = entered.send(());
            let _ = release.recv();
        }
        let out = f();
        self.shared
            .events
            .lock()
            .unwrap()
            .push(format!("{}:{op}:end", self.tag));
        out
    }
}

impl CryptoBackend for TaggedKeychain {
    fn encrypt(&self, account: &str, plaintext: &str) -> Result<StoredEnvelope, String> {
        self.with_hook("encrypt", || self.shared.inner.encrypt(account, plaintext))
    }

    fn decrypt(&self, account: &str, envelope: &StoredEnvelope) -> Result<String, String> {
        self.with_hook("decrypt", || self.shared.inner.decrypt(account, envelope))
    }

    fn delete(&self, account: &str) {
        self.with_hook("delete", || self.shared.inner.delete(account));
    }
}

fn seed_encrypted_store(
    dir: &std::path::Path,
    base: &str,
    initial: NativeTokenSet,
) -> (
    Arc<SharedHookState>,
    Arc<TaggedKeychain>,
    Arc<TaggedKeychain>,
    CredentialStore,
    u64,
) {
    let shared = Arc::new(SharedHookState::default());
    let user_kc = shared.tagged("user");
    let refresh_kc = shared.tagged("refresh");
    let mut store = CredentialStore::with_keychain(dir.to_path_buf(), user_kc.clone());
    store.set_keychain_encryption(true).unwrap();
    store.save_oauth(base, initial).unwrap();
    let epoch = runtime().lock().unwrap().epoch(base);
    shared.events.lock().unwrap().clear();
    (shared, user_kc, refresh_kc, store, epoch)
}

fn run_race(
    tag: &str,
    refresh_first: bool,
    op: &'static str,
    want: Option<NativeTokenSet>,
    user_op: impl FnOnce(&mut CredentialStore, &str) + Send,
) -> Vec<String> {
    let (dir, base) = (TempPath::new(tag), format!("https://{tag}.example.test"));
    let (shared, ukc, rkc, mut us, ep) =
        seed_encrypted_store(&dir.0, &base, tok("acc-1", "ref-1", 10, "u-1"));
    let rot = tok("acc-rot", "ref-rot", FUT, "u-1");
    let (d, b) = (dir.0.clone(), base.as_str());
    let run_ref = || save_refreshed_with(d, rkc.clone(), b, rot, ep).unwrap();
    let run_usr = || user_op(&mut us, b);
    let (ready, done) = (Barrier::new(2), AtomicBool::new(false));
    let gate = if refresh_first { &rkc } else { &ukc };
    std::thread::scope(|s| {
        type Job<'a> = Box<dyn FnOnce() + Send + 'a>;
        let (f1, f2): (Job<'_>, Job<'_>) = if refresh_first {
            (Box::new(run_ref), Box::new(run_usr))
        } else {
            (Box::new(run_usr), Box::new(run_ref))
        };
        let (entered, release) = gate.arm(op);
        let t1 = s.spawn(f1);
        entered.recv().unwrap();
        assert!(persist_lock().try_lock().is_err());
        if op == "encrypt" {
            assert!(is_current_epoch(b, ep));
        }
        let t2 = s.spawn(|| {
            ready.wait();
            f2();
            done.store(true, Ordering::SeqCst);
        });
        ready.wait();
        std::thread::yield_now();
        assert!(!done.load(Ordering::SeqCst));
        release.send(()).unwrap();
        t1.join().unwrap();
        t2.join().unwrap();
    });
    let disk =
        CredentialStore::with_keychain(dir.0.clone(), shared.tagged("check")).load_oauth(&base);
    assert_eq!((runtime_oauth(&base), disk), (want.clone(), want));
    if runtime_oauth(&base).is_none() {
        assert!(!shared.inner.contains(&base));
    }
    clear_runtime_record(&base);
    shared.events()
}

#[test]
fn clear_oauth_racing_refresh_persist_never_resurrects_tokens() {
    let ev = run_race("race-clear-a", true, "encrypt", None, |s, b| {
        s.clear_oauth(b).unwrap();
    });
    let pos = |k: &str| ev.iter().position(|e| e == k).unwrap();
    assert!(
        pos("refresh:encrypt:end") < pos("user:delete:start"),
        "{ev:?}"
    );
    let ev_b = run_race("race-clear-b", false, "delete", None, |s, b| {
        s.clear_oauth(b).unwrap();
    });
    assert!(!ev_b.iter().any(|e| e.starts_with("refresh:encrypt")));
}

#[test]
fn relogin_save_oauth_racing_refresh_persist_is_never_overwritten() {
    let relogin = tok("acc-new", "ref-new", 2_600_000_000, "u-2");
    let (r1, r2) = (relogin.clone(), relogin.clone());
    let ev = run_race(
        "race-relogin-a",
        true,
        "encrypt",
        Some(relogin.clone()),
        |s, b| {
            s.save_oauth(b, r1).unwrap();
        },
    );
    let pos = |k: &str| ev.iter().position(|e| e == k).unwrap();
    assert!(
        pos("refresh:encrypt:end") < pos("user:encrypt:start"),
        "{ev:?}"
    );
    let ev_b = run_race("race-relogin-b", false, "encrypt", Some(relogin), |s, b| {
        s.save_oauth(b, r2).unwrap();
    });
    assert!(!ev_b.iter().any(|e| e.starts_with("refresh:encrypt")));
}

#[test]
fn concurrent_saves_to_distinct_urls_do_not_clobber_each_other() {
    let dir = TempPath::new("race-distinct");
    let (url_a, url_b) = (
        "https://race-dist-a.example.test",
        "https://race-dist-b.example.test",
    );
    let shared = Arc::new(SharedHookState::default());
    let (kc_a, kc_b) = (shared.tagged("a"), shared.tagged("b"));
    let mut store_a = CredentialStore::with_keychain(dir.0.clone(), kc_a.clone());
    store_a.set_keychain_encryption(true).unwrap();
    let mut store_b = CredentialStore::with_keychain(dir.0.clone(), kc_b);
    let ready = Barrier::new(2);
    std::thread::scope(|s| {
        let (entered, release) = kc_a.arm("encrypt");
        let ta = s.spawn(|| store_a.save_session_token(url_a, "tok-a").unwrap());
        entered.recv().unwrap();
        let tb = s.spawn(|| {
            ready.wait();
            store_b.save_session_token(url_b, "tok-b").unwrap();
        });
        ready.wait();
        std::thread::yield_now();
        release.send(()).unwrap();
        ta.join().unwrap();
        tb.join().unwrap();
    });
    let reloaded = CredentialStore::with_keychain(dir.0.clone(), shared.tagged("check"));
    assert_eq!(reloaded.load_session_token(url_a).as_deref(), Some("tok-a"));
    assert_eq!(reloaded.load_session_token(url_b).as_deref(), Some("tok-b"));
    clear_runtime_record(url_a);
    clear_runtime_record(url_b);
}

#[test]
fn concurrent_save_clear_and_refresh_do_not_deadlock() {
    let dir = TempPath::new("race-deadlock");
    let base = "https://race-deadlock.example.test";
    let other = "https://race-deadlock-other.example.test";
    let kc = Arc::new(RecordingKeychain::default());
    let mut seed = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
    seed.set_keychain_encryption(true).unwrap();
    seed.save_session_token(other, "keep-other").unwrap();

    for i in 0..16_u32 {
        let initial = tok(&format!("init-{i}"), &format!("ri-{i}"), 10, "u-0");
        let rotated = tok(
            &format!("rot-{i}"),
            &format!("rr-{i}"),
            2_500_000_000,
            "u-0",
        );
        let fresh = tok(
            &format!("new-{i}"),
            &format!("rn-{i}"),
            2_600_000_000,
            "u-1",
        );
        seed.save_oauth(base, initial).unwrap();
        let epoch = runtime().lock().unwrap().epoch(base);
        let mut s_save = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
        let mut s_clear = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
        let start = Barrier::new(4);
        std::thread::scope(|s| {
            let t1 = s.spawn(|| {
                start.wait();
                s_save.save_oauth(base, fresh.clone()).unwrap();
            });
            let t2 = s.spawn(|| {
                start.wait();
                if i % 2 == 0 {
                    s_clear.clear_oauth(base).unwrap();
                } else {
                    s_clear.clear_url(base).unwrap();
                }
            });
            let t3 = s.spawn(|| {
                start.wait();
                save_refreshed_with(dir.0.clone(), kc.clone(), base, rotated.clone(), epoch)
                    .unwrap();
            });
            start.wait();
            t1.join().unwrap();
            t2.join().unwrap();
            t3.join().unwrap();
        });
        let reloaded = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
        let disk_oauth = reloaded.load_oauth(base);
        assert_eq!(disk_oauth, runtime_oauth(base), "iter={i}");
        assert!(
            disk_oauth.is_none() || disk_oauth.as_ref() == Some(&fresh),
            "iter={i} got stale {disk_oauth:?}"
        );
        assert_eq!(
            reloaded.load_session_token(other).as_deref(),
            Some("keep-other")
        );
    }
    clear_runtime_record(base);
    clear_runtime_record(other);
}

#[test]
fn stale_store_header_save_preserves_intervening_oauth_refresh() {
    for encrypted in [false, true] {
        let dir = TempPath::new(if encrypted {
            "stale-hdr-kc"
        } else {
            "stale-hdr"
        });
        let base = format!("https://stale-hdr-{encrypted}.example.test");
        let kc = Arc::new(RecordingKeychain::default());
        let mut store_a = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
        if encrypted {
            store_a.set_keychain_encryption(true).unwrap();
        }
        store_a
            .save_oauth(&base, tok("at-1", "rt-1", 10, "u-1"))
            .unwrap();
        let epoch = runtime().lock().unwrap().epoch(&base);
        let rotated = tok("at-2", "rt-2", 2_500_000_000, "u-1");
        if encrypted {
            save_refreshed_with(dir.0.clone(), kc.clone(), &base, rotated.clone(), epoch).unwrap();
        } else {
            save_refreshed_oauth_if_current(dir.0.clone(), &base, rotated.clone(), epoch).unwrap();
        }
        let headers = vec![("X-Custom".into(), "keep".into())];
        store_a.save_headers(&base, headers.clone()).unwrap();
        let reloaded = CredentialStore::with_keychain(dir.0.clone(), kc);
        assert_eq!(store_a.load_oauth(&base), Some(rotated.clone()));
        assert_eq!(reloaded.load_oauth(&base), Some(rotated.clone()));
        assert_eq!(runtime_oauth(&base), Some(rotated));
        assert_eq!(reloaded.load_headers(&base), headers);
        clear_runtime_record(&base);
    }
}

#[test]
fn stale_store_clear_oauth_clears_intervening_oauth_save() {
    for encrypted in [false, true] {
        let dir = TempPath::new(if encrypted {
            "stale-clr-kc"
        } else {
            "stale-clr"
        });
        let base = format!("https://stale-clr-{encrypted}.example.test");
        let kc = Arc::new(RecordingKeychain::default());
        let mut store_a = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
        assert!(store_a.load_oauth(&base).is_none());
        let mut store_b = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
        if encrypted {
            store_b.set_keychain_encryption(true).unwrap();
        }
        store_b
            .save_oauth(&base, tok("at-1", "rt-1", 2_500_000_000, "u-1"))
            .unwrap();
        store_a.clear_oauth(&base).unwrap();
        let reloaded = CredentialStore::with_keychain(dir.0.clone(), kc.clone());
        assert!(store_a.load_oauth(&base).is_none());
        assert!(reloaded.load_oauth(&base).is_none());
        assert!(runtime_oauth(&base).is_none());
        assert!(!kc.contains(&base));
        clear_runtime_record(&base);
    }
}

fn ensure(u: &str, b: &str, f: bool) -> Result<Option<String>, RefreshError> {
    run_rt(1, ensure_fresh_bearer(u, b, f))
}

#[test]
fn ensure_fresh_bearer_uses_fresh_minted_grant_over_stale_record() {
    let dir = TempPath::new("minted-fresh");
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    l.set_nonblocking(true).unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let old = tok("old-acc", "old-ref", 10, "u-old");
    let fresh = tok("new-acc", "new-ref", 2_500_000_000, "u-new");
    sync_runtime_record(&base, &rec_with(old.clone(), vec![]));
    cache_minted_grant(&base, fresh.clone());
    assert_eq!(ensure(&base, "new-acc", false), Ok(None));
    assert_eq!(runtime_oauth(&base), Some(old.clone()));
    assert_eq!(take_minted_grant(&base, "new-acc"), fresh);
    cache_minted_grant(&base, tok("no-ref", "", 0, "u-new"));
    assert_eq!(ensure(&base, "no-ref", false), Ok(None));
    let rej = ensure(&base, "no-ref", true);
    assert_eq!(rej, Err(RefreshError::AuthRejected));
    assert!(matches!(l.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
    assert_eq!(runtime_oauth(&base), Some(old));
    let mut s = CredentialStore::open_dir(dir.0.clone());
    s.save_oauth(&base, fresh.clone()).unwrap();
    assert_eq!(runtime_oauth(&base), Some(fresh));
    clear_runtime_record(&base);
}

#[test]
fn ensure_fresh_bearer_rotates_minted_grant_without_mutating_record() {
    let dir = TempPath::new("minted-rot");
    let _guard = StoreDirGuard::set(Some(dir.0.clone()));
    let r = r#"{"access_token":"new-acc-2","refresh_token":"new-ref-2","expires_at":2600000000}"#;
    let rot = tok("new-acc-2", "new-ref-2", 2_600_000_000, "u-new");
    let want = Ok(Some("new-acc-2".into()));
    for (exp, force) in [(2_500_000_000, true), (0, false)] {
        let (base, srv) = spawn_one_refresh(r);
        let old = tok("old-cur", "old-ref", 10, "u-old");
        let hdrs = vec![("CF-Access-Client-Id".into(), "cid-mint".into())];
        sync_runtime_record(&base, &rec_with(old.clone(), hdrs));
        push_alias(&mut runtime().lock().unwrap().superseded, &base, "old-sup");
        cache_minted_grant(&base, tok("new-acc", "new-ref", exp, "u-new"));
        assert_eq!(ensure(&base, "new-acc", force), want);
        assert_eq!(ensure(&base, "new-acc", false), want);
        let req = srv.join().unwrap();
        let body: Value = serde_json::from_str(req.split_once("\r\n\r\n").unwrap().1).unwrap();
        let lo = req.to_ascii_lowercase();
        assert!(lo.contains("cf-access-client-id: cid-mint") && body["refresh_token"] == "new-ref");
        assert!(!req.contains("old-ref") && runtime_oauth(&base) == Some(old.clone()));
        let disk = CredentialStore::open_dir(dir.0.clone()).load_oauth(&base);
        assert!(disk.is_none() && take_minted_grant(&base, "old-sup") == old);
        assert!(take_minted_grant(&base, "other").refresh_token.is_empty());
        assert_eq!(take_minted_grant(&base, "new-acc"), rot);
        assert!(take_minted_grant(&base, "new-acc").refresh_token.is_empty());
        clear_runtime_record(&base);
    }
}

#[test]
fn ensure_fresh_bearer_stale_bearer_ignores_uncommitted_minted_grant() {
    let url = "https://stale-keeps-rec.example.test";
    let old2 = tok("old-acc-2", "old-ref-2", 2_500_000_000, "u-old");
    let minted = tok("new-acc", "new-ref", 2_600_000_000, "u-new");
    sync_runtime_record(url, &rec_with(old2, vec![]));
    cache_minted_grant(url, minted.clone());
    assert_eq!(ensure(url, "old-acc", false), Ok(Some("old-acc-2".into())));
    assert_eq!(ensure(url, "", false), Ok(Some("old-acc-2".into())));
    assert_eq!(take_minted_grant(url, "new-acc"), minted);
    clear_runtime_record(url);
    let r = r#"{"access_token":"old-rot","refresh_token":"old-ref-rot","expires_at":2500000000}"#;
    let (base, srv) = spawn_one_refresh(r);
    let exp = tok("old-acc", "old-ref", 10, "u-old");
    sync_runtime_record(&base, &rec_with(exp, vec![]));
    cache_minted_grant(&base, minted.clone());
    assert_eq!(ensure(&base, "old-acc", false), Ok(Some("old-rot".into())));
    let req = srv.join().unwrap();
    assert!(req.contains("old-ref") && !req.contains("new-ref"));
    assert_eq!(runtime_oauth(&base).unwrap().access_token, "old-rot");
    assert_eq!(take_minted_grant(&base, "new-acc"), minted);
    clear_runtime_record(&base);
}

#[test]
fn epoch_bump_keeps_minted_aliases_and_clear_oauth_drops_minted() {
    let body =
        r#"{"access_token":"new-acc-2","refresh_token":"new-ref-2","expires_at":2500000000}"#;
    let rot = tok("new-acc-2", "new-ref-2", FUT, "u-new");
    let want = Ok(Some("new-acc-2".into()));
    let (base, srv) = spawn_one_refresh(body);
    let old = |a, r| rec_with(tok(a, r, FUT, "u-old"), vec![]);
    sync_runtime_record(&base, &old("old-1", "old-r1"));
    cache_minted_grant(&base, tok("new-1", "new-r1", 10, "u-new"));
    assert_eq!(ensure(&base, "new-1", false), want);
    let _ = srv.join().unwrap();
    sync_runtime_record(&base, &old("old-2", "old-r2"));
    assert_eq!(ensure(&base, "new-1", false), want);
    assert_eq!(take_minted_grant(&base, "new-1"), rot);
    assert!(
        take_minted_grant(&base, "new-acc-2")
            .refresh_token
            .is_empty()
    );
    clear_runtime_record(&base);

    let dir = TempPath::new("clear-oauth-minted");
    let (b2, srv2) = spawn_one_refresh(body);
    let mut store = CredentialStore::open_dir(dir.0.clone());
    let hdrs = vec![("CF-Access-Client-Id".into(), "cid".into())];
    store
        .save_oauth(&b2, tok("old-1", "old-r1", FUT, "u-old"))
        .unwrap();
    store.save_headers(&b2, hdrs.clone()).unwrap();
    cache_minted_grant(&b2, tok("new-1", "new-r1", 10, "u-new"));
    assert_eq!(ensure(&b2, "new-1", false), want);
    let _ = srv2.join().unwrap();
    store.clear_oauth(&b2).unwrap();
    assert!(runtime_oauth(&b2).is_none() && runtime_headers(&b2) == hdrs);
    assert!(take_minted_grant(&b2, "new-1").refresh_token.is_empty());
    assert!(take_minted_grant(&b2, "new-acc-2").refresh_token.is_empty());
    clear_runtime_record(&b2);
}

#[test]
fn minted_refresh_promoted_to_record_midflight_commits_and_persists() {
    let dir = TempPath::new("minted-promote");
    let _guard = StoreDirGuard::set(Some(dir.0.clone()));
    let run = |a, r, commit: Option<NativeTokenSet>, want_res, want_tok: NativeTokenSet| {
        let (base, srx, rtx, _, srv) = spawn_gated_refresh(ok_json(a, r));
        cache_minted_grant(&base, tok("new-1", "new-r1", 10, "u-prom"));
        let res = run_rt(2, async {
            let b = base.clone();
            let t = tokio::spawn(async move { ensure_fresh_bearer(&b, "new-1", false).await });
            let _ = srx.recv().unwrap();
            let g = take_minted_grant(&base, "new-1");
            let mut s = CredentialStore::open_dir(dir.0.clone());
            s.save_oauth(&base, commit.unwrap_or(g)).unwrap();
            let _ = rtx.send(());
            t.await.unwrap()
        });
        srv.join().unwrap();
        let disk = CredentialStore::open_dir(dir.0.clone()).load_oauth(&base);
        assert_eq!(res, want_res);
        assert_eq!(
            (runtime_oauth(&base), disk),
            (Some(want_tok.clone()), Some(want_tok))
        );
        base
    };
    let rot = tok("new-acc-2", "new-ref-2", FUT, "u-prom");
    let b1 = run(
        "new-acc-2",
        "new-ref-2",
        None,
        Ok(Some("new-acc-2".into())),
        rot.clone(),
    );
    assert_eq!(take_minted_grant(&b1, "new-1"), rot);
    clear_runtime_record(&b1);

    let other = tok("other-1", "other-r1", FUT, "u-other");
    let err = Err(RefreshError::Transport(
        "Sign-in changed while refreshing".into(),
    ));
    let b2 = run("stale-2", "stale-r2", Some(other.clone()), err, other);
    clear_runtime_record(&b2);
}
