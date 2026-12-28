//! PoC1-PoC5, mutant-kill, and file-to-file vs web-to-file rules.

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
// Round 9 tests: PoC1-PoC5, 6 surviving mutants (N01/N04/N05/N07/N08/N10),
// Desktop file-to-file parity vs web -> file block, and 25,000x60 ideal +
// real-WebKit 4-slot slab fuzz models.
// ---------------------------------------------------------------------------

/// Round 9 (item 2 / PoC1_window0): if a forged page navigation's
/// `decide_action` and `did_start_provisional` run synchronously inside
/// `[web_view loadRequest:]` before `finish_load_request(nav)` returns
/// (`approval_nav_ptr == 0`), the host-bound approval must fail closed and
/// `take_approved_document` must return `false`.
#[test]
fn poc1_window0_fails_closed() {
    let a = "hermes-preview://ta/sa/site/index.html";
    let b = "hermes-preview://tb/sb/other/page.html";
    let t0 = std::time::Instant::now();
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(b.to_string(), t0);
    // Inside loadRequest: before finish_load_request returns (approval_nav_ptr == 0):
    assert_eq!(t.host_nav_ptr, 0);
    let consumed = t.take_host_load(b, t0);
    assert!(consumed);
    assert!(t.decide_allow(b, Some(true), true, consumed, false, t0));
    assert!(t.approval_bound_to_host_nav);
    assert_eq!(
        t.approval_nav_ptr, 0,
        "window0: approval_nav_ptr is 0 before loadRequest: returns"
    );
    // Forged page provisional start arrives before loadRequest: returns.
    let prov_matched = t.did_start_provisional(0xBEEF);
    assert!(!prov_matched, "window0: forged nav must never match");
    let page_got_main_frame = t.take_approved_document(b, t0);
    assert!(
        !page_got_main_frame,
        "PoC1_window0: page must not receive main_frame=true when approval_nav_ptr == 0"
    );
    assert_eq!(
        t.approval.pending(),
        None,
        "window0: approval must be revoked"
    );
    // Also test nil WKNavigation* (0) during window0 fails closed.
    let mut t2 = HostNavTracker::default();
    t2.did_commit(a.to_string());
    t2.begin_host_load(b.to_string(), t0);
    let c2 = t2.take_host_load(b, t0);
    assert!(t2.decide_allow(b, Some(true), true, c2, false, t0));
    assert!(
        !t2.did_start_provisional(0),
        "nil WKNavigation* must never match"
    );
    assert!(
        !t2.take_approved_document(b, t0),
        "nil WKNavigation* must fail closed"
    );
}

/// Round 9 (item 3 / PoC2_scheme_before_provisional): `take_approved_document`
/// must return `false` for a host-bound approval until `did_start_provisional`
/// confirms a non-zero `nav_ptr == approval_nav_ptr`.
#[test]
fn poc2_scheme_before_provisional_fails_closed() {
    let a = "hermes-preview://ta/sa/site/index.html";
    let b = "hermes-preview://tb/sb/other/page.html";
    let t0 = std::time::Instant::now();
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(b.to_string(), t0);
    t.finish_load_request(0x200);
    let consumed = t.take_host_load(b, t0);
    assert!(consumed);
    assert!(t.decide_allow(b, Some(true), true, consumed, false, t0));
    assert!(t.approval_bound_to_host_nav);
    // Scheme task arrives BEFORE did_start_provisional confirms 0x200.
    let page_got_main_frame = t.take_approved_document(b, t0);
    assert!(
        !page_got_main_frame,
        "PoC2_scheme_before_provisional: must refuse unconfirmed host-bound approval"
    );
    // A late forged provisional start revokes the still-unconfirmed approval.
    let late_prov_matched = t.did_start_provisional(0xBAD);
    assert!(!late_prov_matched);
    assert_eq!(t.approval.pending(), None);

    // Positive control: once matching did_start_provisional(0x200) arrives,
    // the scheme task succeeds exactly once.
    let mut t2 = HostNavTracker::default();
    t2.did_commit(a.to_string());
    t2.begin_host_load(b.to_string(), t0);
    t2.finish_load_request(0x200);
    let c2 = t2.take_host_load(b, t0);
    assert!(t2.decide_allow(b, Some(true), true, c2, false, t0));
    assert!(
        !t2.take_approved_document(b, t0),
        "unconfirmed attempt refused"
    );
    assert!(
        t2.did_start_provisional(0x200),
        "matching provisional confirms"
    );
    assert!(
        t2.take_approved_document(b, t0),
        "confirmed scheme task succeeds once"
    );
    assert!(!t2.take_approved_document(b, t0), "single-use only");
}

/// Round 9 (item 1 / PoC3_aba_pointer_reuse): simulates WebKit's 4-slot
/// `WKNavigation*` slab. With Wings retaining `WKNavigation` while
/// `host_nav_ptr` / `approval_nav_ptr` references it (round 9 `Shared`
/// behavior), a freed slab slot can never be recycled onto a racing page
/// navigation while the tracker still compares against that pointer.
#[test]
fn poc3_aba_pointer_reuse_prevented_when_retained() {
    struct Slab {
        free: Vec<usize>,
        refs: std::collections::HashMap<usize, usize>,
    }
    impl Slab {
        fn new() -> Self {
            Self {
                free: vec![0x7bfac7d000, 0x7bfac7bc00, 0x7bfac7a800, 0x7bfac79400],
                refs: Default::default(),
            }
        }
        fn alloc(&mut self) -> usize {
            let p = self.free.pop().expect("slab has free slot");
            self.refs.insert(p, 1);
            p
        }
        fn retain(&mut self, p: usize) {
            if p != 0 {
                let c = self
                    .refs
                    .get_mut(&p)
                    .expect("cannot retain a freed WKNavigation");
                *c += 1;
            }
        }
        fn release(&mut self, p: usize) {
            if p == 0 {
                return;
            }
            if let Some(c) = self.refs.get_mut(&p) {
                *c -= 1;
                if *c == 0 {
                    self.refs.remove(&p);
                    self.free.push(p);
                }
            }
        }
    }
    fn sync_retained(t: &HostNavTracker, slab: &mut Slab, rh: &mut usize, ra: &mut usize) {
        if *rh != t.host_nav_ptr {
            slab.release(*rh);
            *rh = t.host_nav_ptr;
            slab.retain(*rh);
        }
        if *ra != t.approval_nav_ptr {
            slab.release(*ra);
            *ra = t.approval_nav_ptr;
            slab.retain(*ra);
        }
    }
    let a = "hermes-preview://ta/sa/site/index.html";
    let b = "hermes-preview://tb/sb/other/page.html";
    let t0 = std::time::Instant::now();
    let mut slab = Slab::new();
    let (mut rh, mut ra) = (0usize, 0usize);
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(b.to_string(), t0);
    let host_nav = slab.alloc();
    t.finish_load_request(host_nav);
    sync_retained(&t, &mut slab, &mut rh, &mut ra);
    let consumed = t.take_host_load(b, t0);
    assert!(consumed);
    assert!(t.decide_allow(b, Some(true), true, consumed, false, t0));
    sync_retained(&t, &mut slab, &mut rh, &mut ra);
    // Silent drop: WebKit releases its own ref AND expiry runs.
    let expired = t.expire_if_stale(t0 + HOST_NAV_TIMEOUT);
    assert!(expired);
    slab.release(host_nav);
    sync_retained(&t, &mut slab, &mut rh, &mut ra);
    // Because Wings retains host_nav while host_nav_ptr/approval_nav_ptr != 0,
    // the racing page navigation MUST get a distinct address (no ABA).
    let page_nav = slab.alloc();
    assert_ne!(
        page_nav, host_nav,
        "PoC3: retained WKNavigation must prevent slab address reuse"
    );
    let aba_prov_matched = t.did_start_provisional(page_nav);
    assert!(
        !aba_prov_matched,
        "PoC3: page nav must not match retained host_nav"
    );
    assert!(!t.take_approved_document(b, t0 + HOST_NAV_TIMEOUT));
    // Cleanup releases Wings's retains back to 0 leaked objects.
    t.reset();
    sync_retained(&t, &mut slab, &mut rh, &mut ra);
    slab.release(page_nav);
    assert!(
        slab.refs.is_empty(),
        "retain/release balance must be 0 leaks"
    );
}

/// Round 9 (item 4 / PoC4_host_load_stolen): a racing page navigation
/// submitting the pending host URL must not steal/destroy the host's
/// `host_loads` slot; once the page fails identity confirmation, the host's
/// own subsequent `decide_action` still matches and commits.
#[test]
fn poc4_host_load_not_stolen_by_racing_page() {
    let a = "hermes-preview://ta/sa/site/index.html";
    let b = "hermes-preview://tb/sb/other/page.html";
    let t0 = std::time::Instant::now();
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(b.to_string(), t0);
    t.finish_load_request(0x100);
    // Racing page submits B before the host's own decide_action.
    let page_matched = t.take_host_load(b, t0);
    assert!(page_matched);
    assert!(t.decide_allow(b, Some(true), true, page_matched, false, t0));
    // Page's provisional start fails identity check and its approval is revoked.
    let page_prov_matched = t.did_start_provisional(0xBAD);
    assert!(!page_prov_matched);
    assert!(
        !t.take_approved_document(b, t0),
        "page must never receive main_frame=true"
    );
    // Host's own decide_action arrives next: host_loads must still be eligible!
    let host_matched = t.take_host_load(b, t0);
    assert!(
        host_matched,
        "PoC4_host_load_stolen: host's slot must not be stolen by racing page"
    );
    assert!(t.decide_allow(b, Some(true), true, host_matched, false, t0));
    assert!(t.did_start_provisional(0x100), "host's real nav matches");
    assert!(
        t.host_loads.is_empty(),
        "host_loads cleared once host provisional start confirms"
    );
    assert!(
        t.take_approved_document(b, t0),
        "host receives main_frame=true"
    );
    t.did_commit(b.to_string());
    assert_eq!(t.committed_url, b);
}

/// Round 9 (decision 7 / PoC5): a post-provisional load stays in flight with
/// no timer until a terminal callback or superseding load; a superseding host
/// load abandons the old one, makes the old approval unusable, and commits.
#[test]
fn poc5_post_provisional_silent_drop_and_supersede() {
    let a = "hermes-preview://ta/sa/site/index.html";
    let b = "hermes-preview://tb/sb/other/page.html";
    let c = "hermes-preview://tc/sc/third/doc.html";
    let t0 = std::time::Instant::now();
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(b.to_string(), t0);
    t.finish_load_request(0x100);
    let m = t.take_host_load(b, t0);
    assert!(m);
    assert!(t.decide_allow(b, Some(true), true, m, false, t0));
    assert!(t.did_start_provisional(0x100));
    assert!(
        t.host_nav_started_at.is_none(),
        "no timer after provisional start"
    );
    assert!(t.host_nav_in_flight);
    // Re-entering decide_allow after provisional start must not re-arm a timer.
    assert!(t.decide_allow(b, Some(true), true, true, false, t0));
    assert!(
        t.host_nav_started_at.is_none(),
        "R9_04: post-provisional decide_allow must not re-arm timer"
    );
    // Even after 60 s with no terminal callback, post-provisional stays in flight (no timer).
    assert!(!t.expire_if_stale(t0 + std::time::Duration::from_secs(60)));
    assert!(t.host_nav_in_flight);
    assert!(t.host_nav_started_at.is_none());
    // A new host load supersedes the silently-dropped post-provisional load.
    let t1 = t0 + std::time::Duration::from_secs(61);
    t.begin_host_load(c.to_string(), t1);
    t.finish_load_request(0x200);
    assert!(
        !t.take_host_load(b, t1),
        "old host URL unusable after supersede"
    );
    assert!(
        !t.take_approved_document(b, t1),
        "old approval unusable after supersede"
    );
    assert!(
        !t.did_start_provisional(0x100),
        "old nav ptr unusable after supersede"
    );
    // New load commits normally.
    let mc = t.take_host_load(c, t1);
    assert!(mc);
    assert!(t.decide_allow(c, Some(true), true, mc, false, t1));
    assert!(t.did_start_provisional(0x200));
    assert!(t.take_approved_document(c, t1));
    t.did_commit(c.to_string());
    assert_eq!(t.committed_url, c);
    assert!(!t.host_nav_in_flight);
}

/// Round 9 (item 5): explicitly kill surviving mutants N01, N04, N05, and N10.
/// (N07 and N08 are killed in `redact_trace_url_hides_all_secrets_paths_queries_and_fragments`.)
#[test]
fn host_nav_r9_kill_surviving_mutants() {
    let a = "hermes-preview://ta/sa/site/index.html";
    let b = "hermes-preview://tb/sb/other/page.html";
    let t0 = std::time::Instant::now();

    // N01_take_approved_keeps_bound_flag:
    // After take_approved_document returns true, approval_bound_to_host_nav
    // and approval_nav_ptr must both be cleared.
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(b.to_string(), t0);
    t.finish_load_request(0x100);
    let m = t.take_host_load(b, t0);
    assert!(t.decide_allow(b, Some(true), true, m, false, t0));
    assert!(t.approval_bound_to_host_nav);
    assert_eq!(t.approval_nav_ptr, 0x100);
    assert!(t.did_start_provisional(0x100));
    assert!(t.take_approved_document(b, t0));
    assert!(
        !t.approval_bound_to_host_nav,
        "N01: approval_bound_to_host_nav must clear"
    );
    assert_eq!(t.approval_nav_ptr, 0, "N01: approval_nav_ptr must clear");
    assert!(
        !t.approval_provisional_confirmed,
        "R10_02: approval_provisional_confirmed must clear"
    );

    // N04_decide_allow_drops_rearm_in_flight:
    // After silent-drop expiry at 5 s, a late decide_action matching host_loads
    // must re-arm host_nav_in_flight so conflicting #fragment navs are cancelled
    // until did_start_provisional or a terminal callback.
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(b.to_string(), t0);
    t.finish_load_request(0x200);
    let t5 = t0 + HOST_NAV_TIMEOUT;
    assert!(t.expire_if_stale(t5));
    assert!(!t.host_nav_in_flight);
    let late = t.take_host_load(b, t5);
    assert!(late);
    assert!(t.decide_allow(b, Some(true), true, late, false, t5));
    assert!(
        t.host_nav_in_flight,
        "N04: late decide_allow must re-arm host_nav_in_flight"
    );
    assert!(
        !t.decide_allow(&format!("{a}#race"), Some(true), false, false, false, t5),
        "N04: conflicting #fragment cancelled"
    );
    assert!(t.did_start_provisional(0x200));
    assert!(t.take_approved_document(b, t5));
    t.did_commit(b.to_string());
    assert!(!t.host_nav_in_flight);

    // N05_did_start_provisional_allows_zero_eq_zero:
    // did_start_provisional(0) when host_nav_ptr == 0 must return false and
    // leave host_nav_started_at armed.
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(b.to_string(), t0);
    assert_eq!(t.host_nav_ptr, 0);
    assert!(t.host_nav_started_at.is_some());
    assert!(!t.did_start_provisional(0), "N05: 0 must never equal 0");
    assert!(
        t.host_nav_started_at.is_some(),
        "N05: timer must stay armed"
    );

    // N10_did_finish_ignores_nav_ptr_mismatch:
    // With host_nav_ptr == 0x100 active, did_finish(0xDEAD, now) must leave
    // host_nav_in_flight and approval intact.
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(b.to_string(), t0);
    t.finish_load_request(0x100);
    let m = t.take_host_load(b, t0);
    assert!(t.decide_allow(b, Some(true), true, m, false, t0));
    assert!(t.host_nav_in_flight);
    assert_eq!(t.approval.pending(), Some(b));
    t.did_finish(0xDEAD, t0);
    assert!(
        t.host_nav_in_flight,
        "N10: mismatched did_finish must not clear host_nav_in_flight"
    );
    assert_eq!(
        t.approval.pending(),
        Some(b),
        "N10: mismatched did_finish must not clear approval"
    );
}

/// Round 9 (decision 8): Desktop allows file-to-file main-frame navigation to
/// sibling and elsewhere non-sensitive files (Hermes Desktop (`preview-file-scope.ts:28-34`)),
/// while a web-origin page can never open a local file (raw `file:` or cached
/// `hermes-preview:`).
#[cfg(unix)]
#[test]
fn desktop_file_to_file_allowed_and_web_to_file_blocked() {
    let fx = fixture("r9-scope");
    let ctx = fx.ctx();
    let elsewhere = fx.at("elsewhere/doc.html");
    fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
    fs::write(&elsewhere, "<h1>elsewhere</h1>").unwrap();
    let elsewhere_real = fs::canonicalize(&elsewhere).unwrap();
    let sibling = fx.at("B/page.html");
    let sibling_real = fs::canonicalize(&sibling).unwrap();

    // 1. From committed local HTML document A/index.html:
    let (mut gate, a_url) = preview_gate(&fx.at("A/index.html"), &ctx);
    gate.did_navigate(&a_url, &ctx);
    let a_dir = a_url.rsplit_once('/').unwrap().0;
    // Relative sibling folder link.
    let sib_rel = format!("{a_dir}/../B/page.html");
    assert!(matches!(
        decide_navigation(&NavRequest { url: &sib_rel, main_frame: true, from_host: false, download: false }, &gate, &ctx),
        NavDecision::LoadFile { path, .. } if path == sibling_real
    ));
    // Relative elsewhere folder link.
    let else_rel = format!("{a_dir}/../elsewhere/doc.html");
    assert!(matches!(
        decide_navigation(&NavRequest { url: &else_rel, main_frame: true, from_host: false, download: false }, &gate, &ctx),
        NavDecision::LoadFile { path, .. } if path == elsewhere_real
    ));
    // Raw file: link to sibling and elsewhere.
    let sib_file = url::Url::from_file_path(&sibling_real).unwrap().to_string();
    let else_file = url::Url::from_file_path(&elsewhere_real)
        .unwrap()
        .to_string();
    assert!(matches!(
        decide_navigation(&NavRequest { url: &sib_file, main_frame: true, from_host: false, download: false }, &gate, &ctx),
        NavDecision::LoadFile { path, .. } if path == sibling_real
    ));
    assert!(matches!(
        decide_navigation(&NavRequest { url: &else_file, main_frame: true, from_host: false, download: false }, &gate, &ctx),
        NavDecision::LoadFile { path, .. } if path == elsewhere_real
    ));
    // Sensitive file still blocked from local document.
    let env_file = url::Url::from_file_path(fx.at("A/.env"))
        .unwrap()
        .to_string();
    assert_eq!(
        decide_navigation(
            &NavRequest {
                url: &env_file,
                main_frame: true,
                from_host: false,
                download: false
            },
            &gate,
            &ctx
        ),
        NavDecision::Block(NavBlock::FileNotAllowed)
    );

    // 2. From a web-origin page (https://example.com/), local files are NEVER allowed.
    let cached_a = a_url.clone();
    gate.did_navigate("https://example.com/", &ctx);
    assert_eq!(gate.pin(), None);
    for target in [sib_file.as_str(), else_file.as_str(), cached_a.as_str()] {
        assert_eq!(
            decide_navigation(
                &NavRequest {
                    url: target,
                    main_frame: true,
                    from_host: false,
                    download: false
                },
                &gate,
                &ctx
            ),
            NavDecision::Block(NavBlock::FileNotAllowed),
            "web page must never open {target}"
        );
        assert_eq!(
            decide_navigation(
                &NavRequest {
                    url: target,
                    main_frame: false,
                    from_host: false,
                    download: false
                },
                &gate,
                &ctx
            ),
            NavDecision::Block(NavBlock::FileNotAllowed),
            "web subframe must never open {target}"
        );
    }
}
