//! Redirect chains and finish-load-request after expiry.

#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::path::{Path, PathBuf};
use wings_webview::policy::*;

#[cfg(unix)]
fn file_url(p: &Path) -> String {
    url::Url::from_file_path(p).unwrap().to_string()
}

#[cfg(unix)]
struct Fx {
    root: PathBuf,
}

#[cfg(unix)]
impl Drop for Fx {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[cfg(unix)]
impl Fx {
    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }
    fn write(&self, rel: &str) {
        let p = self.at(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "x").unwrap();
    }
    /// Desktop's default process state: a home that is not the fixture, the
    /// system temp folder, no registered Hermes home.
    fn ctx(&self) -> FileScopeContext {
        FileScopeContext {
            hermes_homes: vec![],
            home_dir: Some(self.at("not-home")),
            temp_dirs: vec![std::env::temp_dir()],
            cwd: self.root.clone(),
        }
    }
}

/// Desktop's `beforeAll` fixture.
#[cfg(unix)]
fn fixture(name: &str) -> Fx {
    let base = std::env::temp_dir().join(format!("wings-file-scope-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();
    let fx = Fx {
        root: fs::canonicalize(&base).unwrap(),
    };
    for rel in [
        "A/index.html",
        "A/style.css",
        "A/sub/data.json",
        "A/.env",
        "B/canary.txt",
        "B/page.html",
    ] {
        fx.write(rel);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(fx.at("B/canary.txt"), fx.at("A/link.txt")).unwrap();
        fx.write("C/index.html");
        fx.write("C/config/local-secrets");
        symlink("config/local-secrets", fx.at("C/.env")).unwrap();
        symlink(".env", fx.at("A/settings.txt")).unwrap();
        symlink("sub", fx.at("A/.ssh")).unwrap();
    }
    fx
}

/// A gate whose committed document is `file`, served through `hermes-preview:`.
#[cfg(unix)]
fn preview_gate(file: &Path, ctx: &FileScopeContext) -> (FileGate, String) {
    let mut gate = FileGate::default();
    let pin = file_pin_for(&file_url(file), ctx).expect("pin");
    let url = gate.preview_url(file, &pin).expect("scheme url");
    gate.did_navigate(&url, ctx);
    (gate, url)
}

// ---------------------------------------------------------------------------
// Round 10 tests: W1 (redirect chains), W2 (finish_load_request after expiry),
// W3 (R10_02 asserted above), W4 (approvals keyed by (nav_ptr, url)),
// and 50,000 × 80 SplitMix64 fuzz (both allocators, ordering kept & violated).
// ---------------------------------------------------------------------------

/// Round 10 (W1 / finding 1): a navigation whose chain contains ANY non-local
/// hop (`http:`, `https:`, `about:`, `data:`, `blob:`, `javascript:`, or a
/// server redirect / non-local `sourceFrame`) can NEVER load a `file:` or
/// `hermes-preview:` URL — even while a local preview document is still
/// committed and even if a host load is in flight. Once the failed navigation
/// terminates (`did_fail`), legitimate local file-to-file links still work.
#[cfg(unix)]
#[test]
fn r10_redirect_chain_never_loads_local_file_or_preview() {
    let fx = fixture("r10-redir");
    let ctx = fx.ctx();
    let outside = fx.at("outside/secret.html");
    fs::create_dir_all(outside.parent().unwrap()).unwrap();
    fs::write(&outside, "<h1>OUTSIDE</h1>").unwrap();
    let outside_real = fs::canonicalize(&outside).unwrap();
    let outside_file_url = url::Url::from_file_path(&outside_real).unwrap().to_string();

    let (mut gate, a_url) = preview_gate(&fx.at("A/index.html"), &ctx);
    gate.did_navigate(&a_url, &ctx);
    let b_url = gate
        .preview_url(
            &fx.at("B/page.html"),
            &file_pin_for(&file_url(&fx.at("B/page.html")), &ctx).unwrap(),
        )
        .unwrap();
    let t0 = std::time::Instant::now();

    // 1. Every non-local hop scheme taints the active main-frame chain before did_commit.
    for hop in [
        "http://attacker.example/redir",
        "https://attacker.example/redir",
        "about:blank",
        "data:text/html,<script>location='x'</script>",
        "blob:https://attacker.example/1234",
        "javascript:void(0)",
    ] {
        let mut t = HostNavTracker::default();
        t.did_commit(a_url.clone());
        assert!(t.decide_allow(hop, Some(true), false, false, false, t0));
        assert!(
            t.active_chain_non_local,
            "hop {hop} must taint active chain"
        );
        let tainted = t.is_chain_tainted(&a_url, false);
        assert!(tainted, "hop {hop} must report chain tainted");
        for target in [outside_file_url.as_str(), a_url.as_str(), b_url.as_str()] {
            for main_frame in [true, false] {
                for from_host in [false, true] {
                    assert_eq!(
                        decide_navigation_in_chain(
                            &NavRequest {
                                url: target,
                                main_frame,
                                from_host,
                                download: false
                            },
                            &gate,
                            &ctx,
                            t.is_chain_tainted(&a_url, from_host),
                        ),
                        NavDecision::Block(NavBlock::FileNotAllowed),
                        "hop={hop} -> target={target} main={main_frame} host={from_host} must block"
                    );
                }
            }
        }
        // Also blocked on direct download flag.
        assert_eq!(
            decide_navigation_in_chain(
                &NavRequest {
                    url: &outside_file_url,
                    main_frame: true,
                    from_host: false,
                    download: true
                },
                &gate,
                &ctx,
                t.is_chain_tainted(&a_url, false),
            ),
            NavDecision::Block(NavBlock::FileNotAllowed),
            "hop={hop} download must block"
        );
        // B1: did_fail never clears active_chain_non_local; only a clean local
        // commit clears it so direct local file-to-file links resume.
        t.did_fail(0);
        assert!(
            t.active_chain_non_local,
            "did_fail must preserve chain taint (B1)"
        );
        assert!(t.is_chain_tainted(&a_url, false));
        t.did_commit(a_url.clone());
        assert!(!t.active_chain_non_local);
        assert!(!t.is_chain_tainted(&a_url, false));
        assert!(matches!(
            decide_navigation_in_chain(
                &NavRequest { url: &outside_file_url, main_frame: true, from_host: false, download: false },
                &gate,
                &ctx,
                t.is_chain_tainted(&a_url, false),
            ),
            NavDecision::LoadFile { path, .. } if path == outside_real
        ));
    }

    // 2. Server redirect revokes an in-flight host load and taints its WKNavigation pointer.
    let mut t = HostNavTracker::default();
    t.did_commit(a_url.clone());
    t.begin_host_load(b_url.clone(), t0);
    t.finish_load_request(0x100);
    let m = t.matches_host_load(&b_url, t0);
    assert!(m);
    assert!(t.decide_allow(&b_url, Some(true), true, m, false, t0));
    t.did_server_redirect(0x100, &outside_file_url);
    assert!(t.active_chain_non_local);
    assert!(t.is_nav_tainted(0x100));
    assert!(t.host_loads.is_empty());
    assert_eq!(t.approval.pending(), None);
    assert!(
        !t.did_start_provisional(0x100),
        "tainted nav must never confirm"
    );
    assert!(!t.take_approved_document_for(0x100, &b_url, t0));
    assert_eq!(
        decide_navigation_in_chain(
            &NavRequest {
                url: &outside_file_url,
                main_frame: true,
                from_host: true,
                download: false
            },
            &gate,
            &ctx,
            t.is_chain_tainted(&a_url, true),
        ),
        NavDecision::Block(NavBlock::FileNotAllowed),
    );
    // did_finish drops only the matching tainted pointer; active_chain_non_local
    // stays latched until a clean local commit (B1).
    t.did_finish(0x100, t0);
    assert!(t.tainted_nav_ptrs.is_empty());
    assert!(
        t.active_chain_non_local,
        "did_finish must preserve chain taint (B1)"
    );
    t.did_commit(a_url.clone());
    assert!(!t.active_chain_non_local);

    // 3. Host non-local load (load_url / load_html) taints the chain until commit/fail.
    let mut t = HostNavTracker::default();
    t.did_commit(a_url.clone());
    t.begin_non_local_load();
    assert!(t.is_chain_tainted(&a_url, true));
    assert_eq!(
        decide_navigation_in_chain(
            &NavRequest {
                url: &outside_file_url,
                main_frame: true,
                from_host: true,
                download: false
            },
            &gate,
            &ctx,
            t.is_chain_tainted(&a_url, true),
        ),
        NavDecision::Block(NavBlock::FileNotAllowed),
    );

    // 4. Non-local sourceFrame taints a page-initiated navigation (main frame or subframe)
    // even with no prior decide_allow recorded.
    let mut t = HostNavTracker::default();
    t.did_commit(a_url.clone());
    assert!(t.is_chain_tainted("https://evil.example/frame", false));
    assert!(t.is_chain_tainted("http://127.0.0.1:1234/redir", false));
    assert!(t.is_chain_tainted("data:text/html,hi", false));
    assert!(!t.is_chain_tainted(&a_url, false));
}

/// Round 10 (W2 / finding 2): if `expire_if_stale` fires before
/// `finish_load_request(nav_ptr)` returns (leaving `host_nav_in_flight = false`
/// and `host_loads` still populated), `finish_load_request` must still record
/// `host_nav_ptr` so the host's own load commits cleanly instead of failing closed.
#[test]
fn r10_finish_load_request_after_stale_expiry_commits_host_load() {
    let a = "hermes-preview://ta/sa/site/index.html";
    let b = "hermes-preview://tb/sb/other/page.html";
    let t0 = std::time::Instant::now();
    let t5 = t0 + HOST_NAV_TIMEOUT;

    // Order A: begin -> expire(+5s) -> finish_load_request(0x100) -> decide -> provisional -> take -> commit.
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(b.to_string(), t0);
    assert!(t.expire_if_stale(t5));
    assert!(!t.host_nav_in_flight);
    assert!(!t.host_loads.is_empty());
    t.finish_load_request(0x100);
    assert_eq!(
        t.host_nav_ptr, 0x100,
        "W2: finish_load_request must record nav_ptr while host_loads is queued"
    );
    let matched = t.matches_host_load(b, t5);
    assert!(matched);
    assert!(t.decide_allow(b, Some(true), true, matched, false, t5));
    assert_eq!(t.approval_nav_ptr, 0x100);
    assert!(
        t.did_start_provisional(0x100),
        "W2: host's own load must confirm"
    );
    assert!(t.host_loads.is_empty());
    assert!(
        t.take_approved_document_for(0x100, b, t5),
        "W2: host's own load must get main_frame=true"
    );
    t.did_commit(b.to_string());
    assert_eq!(t.committed_url, b);
    assert!(t.host_loads.is_empty());
    assert!(!t.host_nav_in_flight);

    // Order B: begin -> expire(+5s) -> decide -> finish_load_request(0x200) -> provisional -> take -> commit.
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(b.to_string(), t0);
    assert!(t.expire_if_stale(t5));
    let matched = t.matches_host_load(b, t5);
    assert!(matched);
    assert!(t.decide_allow(b, Some(true), true, matched, false, t5));
    assert_eq!(t.approval_nav_ptr, 0);
    t.finish_load_request(0x200);
    assert_eq!(t.host_nav_ptr, 0x200);
    assert_eq!(t.approval_nav_ptr, 0x200);
    assert_eq!(t.approval.pending_key(), Some((0x200, b)));
    assert!(t.did_start_provisional(0x200));
    assert!(t.take_approved_document_for(0x200, b, t5));
    t.did_commit(b.to_string());
    assert_eq!(t.committed_url, b);
    assert!(t.host_loads.is_empty());
}

/// Round 10 (W4): every approval is keyed by `(nav_ptr, url)`. Even after
/// `did_start_provisional(host_ptr)` confirms a host-bound approval, a scheme
/// task presenting a different or null `nav_ptr` (or a different URL) is
/// refused without consuming or destroying the host's confirmed approval.
#[test]
fn r10_approval_keyed_by_nav_identity_and_url() {
    let a = "hermes-preview://ta/sa/site/index.html";
    let b = "hermes-preview://tb/sb/other/page.html";
    let c = "hermes-preview://tc/sc/third/doc.html";
    let t0 = std::time::Instant::now();
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(b.to_string(), t0);
    t.finish_load_request(0x100);
    let m = t.matches_host_load(b, t0);
    assert!(m);
    assert!(t.decide_allow(b, Some(true), true, m, false, t0));
    assert_eq!(t.approval.pending_key(), Some((0x100, b)));
    assert!(t.did_start_provisional(0x100));
    assert!(t.approval_provisional_confirmed);

    // Violated WebKit ordering: another navigation's scheme task arrives for the same URL!
    assert!(
        !t.take_approved_document_for(0x200, b, t0),
        "W4: other nav must not consume host approval"
    );
    assert!(
        !t.take_approved_document_for(0, b, t0),
        "W4: null nav must not consume host approval"
    );
    assert!(
        !t.take_approved_document_for(0x100, c, t0),
        "W4: wrong URL must not consume host approval"
    );
    assert_eq!(
        t.approval.pending_key(),
        Some((0x100, b)),
        "W4: refused tasks must leave host approval intact"
    );

    // Host's own task succeeds exactly once.
    assert!(
        t.take_approved_document_for(0x100, b, t0),
        "W4: matching (nav_ptr, url) succeeds"
    );
    assert!(
        !t.take_approved_document_for(0x100, b, t0),
        "W4: single-use"
    );
    assert_eq!(t.approval.pending_key(), None);
}
