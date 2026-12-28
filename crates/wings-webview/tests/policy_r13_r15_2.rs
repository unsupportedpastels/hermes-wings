//! Directory listing metadata, iframe scope, and overlapping redirects.

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use wings_webview::policy::*;

fn file_url(p: &Path) -> String {
    url::Url::from_file_path(p).unwrap().to_string()
}

struct Fx {
    root: PathBuf,
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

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
fn preview_gate(file: &Path, ctx: &FileScopeContext) -> (FileGate, String) {
    let mut gate = FileGate::default();
    let pin = file_pin_for(&file_url(file), ctx).expect("pin");
    let url = gate.preview_url(file, &pin).expect("scheme url");
    gate.did_navigate(&url, ctx);
    (gate, url)
}

/// The folder URL of a `hermes-preview:` document: origin, path secret and
/// the folder's absolute path, so `{base}/{rel}` names a file next to it.
fn origin_of(url: &str) -> String {
    url.rsplit_once('/').unwrap().0.to_string()
}

#[cfg(unix)]
#[test]
fn r13_l7_directory_listing_uses_symlink_metadata() {
    let fx = fixture("r13l7");
    let target = fx.at("B/big-target.txt");
    fs::write(&target, vec![b'x'; 4096]).unwrap();
    let link_file = fx.at("A/link-out.txt");
    let link_dir = fx.at("A/link-dir");
    let dangling = fx.at("A/dangling.txt");
    std::os::unix::fs::symlink(&target, &link_file).unwrap();
    std::os::unix::fs::symlink(fx.at("B"), &link_dir).unwrap();
    std::os::unix::fs::symlink(fx.at("B/missing.txt"), &dangling).unwrap();

    let html = directory_listing_html(&fx.at("A")).unwrap();
    assert!(
        html.contains("link-out.txt"),
        "listing should show entry name"
    );
    assert!(
        !html.contains("4.0 kB"),
        "symlink target size must not leak: {html}"
    );
    assert!(
        !html.contains("link-dir/"),
        "symlink to directory must not be followed: {html}"
    );
    assert!(
        html.contains("dangling.txt"),
        "dangling symlink renders without following target"
    );
}

#[test]
fn r14_w4_initial_iframe_loads_in_scope() {
    let fx = fixture("r14w4");
    let ctx = fx.ctx();
    fs::write(fx.at("A/sub.html"), "<!doctype html><p>sub</p>").unwrap();
    let (gate, a_url) = preview_gate(&fx.at("A/index.html"), &ctx);
    let sub_url = format!("{}/sub.html", origin_of(&a_url));
    let (_b_gate, b_url) = preview_gate(&fx.at("B/canary.txt"), &ctx);
    let mut hn = HostNavTracker::default();
    hn.did_commit(a_url.clone());

    // WebKit d8d69da3 (safari-7625.2.8.11-branch, macOS 27.2 26B8119): new subframe
    // reports "" (WebFrameProxy.cpp:567, FrameLoadState.h:93, WKFrameInfo.mm:61-65);
    // committed blank/srcdoc iframes report "about:blank" / "about:srcdoc" (FrameLoadState.cpp:109).
    for (label, prev_url) in [
        ("initial_empty", ""),
        ("about_blank", "about:blank"),
        ("about_srcdoc", "about:srcdoc"),
        ("later_in_scope", sub_url.as_str()),
    ] {
        assert!(
            !subframe_target_prev_taints(Some(false), prev_url),
            "{label} prev={prev_url:?}"
        );
        let ct = hn.is_chain_tainted(&a_url, false)
            || subframe_target_prev_taints(Some(false), prev_url);
        let req = NavRequest {
            url: &sub_url,
            main_frame: false,
            from_host: false,
            download: false,
        };
        assert_eq!(
            resolve_target_decision(
                decide_navigation_in_chain(&req, &gate, &ctx, ct),
                Some(false)
            ),
            NavDecision::Allow,
            "{label} in-scope iframe must load"
        );
        // Out-of-scope file must remain blocked.
        let bad_req = NavRequest {
            url: &b_url,
            main_frame: false,
            from_host: false,
            download: false,
        };
        assert_eq!(
            resolve_target_decision(
                decide_navigation_in_chain(&bad_req, &gate, &ctx, ct),
                Some(false)
            ),
            NavDecision::Block(NavBlock::FileNotAllowed),
            "{label} out-of-scope iframe must stay blocked"
        );
    }

    // Later cross-origin / malformed / whitespace / bare-scheme targets still fail closed.
    for bad_prev in [
        "   ",
        "file://",
        "hermes-preview://",
        "http://evil.example/",
        "https://evil.example/frame.html",
        "data:text/html,x",
        "blob:https://evil.example/123",
        " about:blank",
        "about:blank ",
    ] {
        assert!(
            subframe_target_prev_taints(Some(false), bad_prev),
            "prev={bad_prev:?}"
        );
    }
    // Missing (nil) targetFrame.request or URL still fails closed.
    assert!(subframe_target_prev_opt_taints(Some(false), None));
    assert!(!subframe_target_prev_opt_taints(Some(false), Some("")));
    assert!(!subframe_target_prev_opt_taints(
        Some(false),
        Some("about:blank")
    ));
    assert!(!subframe_target_prev_opt_taints(
        Some(false),
        Some("about:srcdoc")
    ));
    assert!(subframe_target_prev_opt_taints(
        Some(false),
        Some("http://evil.example/")
    ));
    assert!(!subframe_target_prev_opt_taints(Some(true), None));
    assert!(!subframe_target_prev_opt_taints(None, None));
}

#[test]
fn r14_w2_stop_and_same_url_reload_cancel_deferred() {
    let fx = fixture("r14w2");
    let ctx = fx.ctx();
    let (gate, a_url) = preview_gate(&fx.at("A/index.html"), &ctx);
    let b_path = fx.at("B/canary.txt");
    let b_pin = file_pin_for(&file_url(&b_path), &ctx).unwrap();
    let a2_url = format!("{}/page2.html", origin_of(&a_url));
    let a_frag = format!("{a_url}#sec");
    let now = std::time::Instant::now();

    // Same-URL non-host reload must bump host_generation so queued deferred LoadFile cancels.
    assert!(should_bump_host_generation_on_allow(
        &a_url,
        &a_url,
        Some(true),
        false,
        true
    ));
    // Mismatched reload also bumps.
    assert!(should_bump_host_generation_on_allow(
        &a_url,
        &a2_url,
        Some(true),
        false,
        true
    ));
    // Non-local main-frame nav always bumps.
    assert!(should_bump_host_generation_on_allow(
        &a_url,
        "https://example.com/",
        Some(true),
        false,
        false
    ));
    assert!(should_bump_host_generation_on_allow(
        &a_url,
        "https://example.com/",
        Some(true),
        true,
        false
    ));
    // Non-fragment local nav bumps.
    assert!(should_bump_host_generation_on_allow(
        &a_url,
        &a2_url,
        Some(true),
        false,
        false
    ));
    // Same-document fragment nav does not bump.
    assert!(!should_bump_host_generation_on_allow(
        &a_url,
        &a_frag,
        Some(true),
        false,
        false
    ));
    // Host-initiated local load does not bump.
    assert!(!should_bump_host_generation_on_allow(
        &a_url,
        &a_url,
        Some(true),
        true,
        false
    ));
    // Subframe nav does not bump.
    assert!(!should_bump_host_generation_on_allow(
        &a_url,
        &a2_url,
        Some(false),
        false,
        true
    ));

    // End-to-end check with can_run_deferred_file_load for same-URL reload.
    let mut hn = HostNavTracker::default();
    hn.did_commit(a_url.clone());
    let mut hgen = 10u64;
    let queued_gen = hgen;
    assert!(hn.decide_allow(&a_url, Some(true), false, false, true, now));
    if should_bump_host_generation_on_allow(&a_url, &a_url, Some(true), false, true) {
        hgen += 1;
    }
    assert!(!can_run_deferred_file_load(
        &hn,
        queued_gen,
        hgen,
        &gate,
        &b_path,
        b_pin.read_access(),
        &ctx
    ));
}

#[test]
fn r14_w5_overlapping_redirects_per_nav() {
    let mut hn = HostNavTracker::default();
    hn.did_server_redirect(0x100, "http://evil.example/r1");
    hn.did_server_redirect(0x101, "http://evil.example/r2");
    assert!(hn.pending_server_redirect);
    assert!(hn.has_pending_server_redirect_for(0x100));
    assert!(hn.has_pending_server_redirect_for(0x101));
    // Ending the newest redirecting navigation must keep the older one pending.
    hn.did_fail(0x101);
    assert!(
        hn.pending_server_redirect,
        "ending newest 0x101 cleared older 0x100 pending redirect"
    );
    assert!(hn.has_pending_server_redirect_for(0x100));
    assert!(!hn.has_pending_server_redirect_for(0x101));
    assert!(hn.active_chain_non_local);
    // Ending the older one clears pending_server_redirect.
    hn.did_fail(0x100);
    assert!(!hn.pending_server_redirect);
    assert!(!hn.has_pending_server_redirect_for(0x100));
    assert!(hn.active_chain_non_local);

    // did_commit_for clears only the committing nav's redirect entry.
    let mut hn_cm = HostNavTracker::default();
    hn_cm.did_server_redirect(0x200, "http://evil.example/r1");
    hn_cm.did_server_redirect(0x201, "http://evil.example/r2");
    hn_cm.did_commit_for(0x201, "http://evil.example/final".into());
    assert!(hn_cm.has_pending_server_redirect_for(0x200));
    assert!(!hn_cm.has_pending_server_redirect_for(0x201));
    assert!(hn_cm.pending_server_redirect);
    hn_cm.did_fail(0x200);
    assert!(!hn_cm.pending_server_redirect);

    // Ending an unrelated nav while a null redirect is pending must keep it pending.
    let mut hn_null = HostNavTracker::default();
    hn_null.did_server_redirect(0, "http://evil.example/r0");
    hn_null.did_fail(0x999);
    assert!(
        hn_null.pending_server_redirect,
        "unrelated 0x999 cleared null redirect"
    );
    assert!(hn_null.has_pending_server_redirect_for(0));
    hn_null.did_fail(0);
    assert!(!hn_null.pending_server_redirect);
    assert!(hn_null.active_chain_non_local);
}

#[test]
fn r14_w6_file_url_host_validation() {
    let fx = fixture("r14w6");
    let ctx = fx.ctx();
    let (_gate, a_url) = preview_gate(&fx.at("A/index.html"), &ctx);
    let mut hn = HostNavTracker::default();
    hn.did_commit(a_url.clone());

    // Desktop desktop main-process preview-file-scope.ts:53-61 -> desktop main-process hardening.ts:604 (fileURLToPath):
    // non-local hosts are rejected; empty host and localhost are accepted on POSIX.
    for bad in [
        "file://evil.example/foo",
        "file://127.0.0.1/foo",
        "file://[::1]/foo",
    ] {
        assert!(
            hn.is_chain_tainted(bad, false),
            "non-local host must be rejected: {bad:?}"
        );
    }
    for ok in [
        "file:///tmp/index.html",
        "file://localhost/tmp/index.html",
        "file://LOCALHOST/tmp/index.html",
    ] {
        assert!(
            !hn.is_chain_tainted(ok, false),
            "local host must be accepted like fileURLToPath: {ok:?}"
        );
    }
}

#[test]
fn r15_b3_shared_handlers_cap_and_generation() {
    let t0 = std::time::Instant::now();
    let base = "hermes-preview://tok/index.html";

    // Unkeyed approval must be rejected by handle_scheme_task_approval.
    let mut hn = HostNavTracker::default();
    hn.approval_bound_to_host_nav = true;
    hn.approval_nav_ptr = 0x10;
    hn.approval_provisional_confirmed = true;
    hn.approval
        .approve_for_against_with_cap(0x10, base, "", false, None);
    assert_eq!(
        handle_scheme_task_approval(&mut hn, base, base, t0),
        (true, false)
    );

    // Host-minted capability approval: wrong/empty mainDocumentURL fails closed
    // without consuming; matching mainDocumentURL consumes exactly once.
    let mut hn2 = HostNavTracker::default();
    let cap_url = hn2.begin_host_load_with_cap(base, t0);
    hn2.finish_load_request(0x20);
    assert!(hn2.matches_host_load_cap(&cap_url, t0));
    assert!(hn2.decide_allow(&cap_url, Some(true), true, true, false, t0));
    assert!(hn2.did_start_provisional(0x20));
    assert_eq!(
        handle_scheme_task_approval(&mut hn2, "", &cap_url, t0),
        (false, false)
    );
    assert_eq!(
        handle_scheme_task_approval(&mut hn2, "hermes-preview://other/x.html", &cap_url, t0),
        (false, false)
    );
    assert_eq!(
        handle_scheme_task_approval(&mut hn2, &cap_url, &cap_url, t0),
        (true, true)
    );
    assert_eq!(
        handle_scheme_task_approval(&mut hn2, &cap_url, &cap_url, t0),
        (true, false)
    );

    // handle_server_redirect bumps generation once and taints the nav.
    let mut hn3 = HostNavTracker::default();
    let mut host_gen = 7u64;
    handle_server_redirect(&mut hn3, 0x30, "http://evil.example/r", || host_gen += 1);
    assert_eq!(host_gen, 8);
    assert!(hn3.is_nav_tainted(0x30));
    assert!(hn3.has_pending_server_redirect_for(0x30));
    assert!(hn3.active_chain_non_local);
}

#[test]
fn r15_b4_blocked_main_frame_preserves_other_nav_redirect() {
    let mut hn = HostNavTracker::default();
    hn.did_server_redirect(0x100, "http://evil.example/r1");
    hn.did_server_redirect(0x101, "http://evil.example/r2");

    // A blocked main-frame FileNotAllowed action carries no WKNavigation*; it
    // must NOT drop 0x100 or 0x101 from pending_server_redirect_navs or taint.
    assert!(handle_blocked_nav_action(
        &mut hn,
        true,
        false,
        &NavBlock::FileNotAllowed
    ));
    assert!(hn.pending_server_redirect);
    assert!(hn.has_pending_server_redirect());
    assert!(hn.has_pending_server_redirect_for(0x100));
    assert!(hn.has_pending_server_redirect_for(0x101));
    assert!(hn.is_nav_tainted(0x100));
    assert!(hn.is_nav_tainted(0x101));
    assert!(hn.active_chain_non_local);

    // Non-main-frame and non-FileNotAllowed blocks report false and preserve entries.
    assert!(!handle_blocked_nav_action(
        &mut hn,
        false,
        false,
        &NavBlock::FileNotAllowed
    ));
    assert!(!handle_blocked_nav_action(
        &mut hn,
        true,
        false,
        &NavBlock::ExternalProtocol
    ));
    assert!(hn.has_pending_server_redirect_for(0x100));
    assert!(hn.has_pending_server_redirect_for(0x101));

    // Tainted nav 0x100 attempting to commit a local document stays tainted.
    hn.did_commit_for(0x100, "hermes-preview://tok/index.html".into());
    assert!(hn.active_chain_non_local);
    assert!(!hn.has_pending_server_redirect_for(0x100));
    assert!(hn.has_pending_server_redirect_for(0x101));
    assert!(hn.pending_server_redirect);

    // Ending 0x101 clears the last pending redirect entry.
    hn.did_fail(0x101);
    assert!(!hn.has_pending_server_redirect());
    assert!(!hn.pending_server_redirect);
    assert!(hn.active_chain_non_local);
}
