//! Deferred-load race, preview headers, and fail-closed edges.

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

// ---------------------------------------------------------------------------
// Round 13 security review fixes (H1, M2, M3, M4, L6, L7)
// ---------------------------------------------------------------------------

#[test]
fn r13_h1_deferred_file_load_race_blocked() {
    let fx = fixture("r13h1");
    let ctx = fx.ctx();
    let a_path = fx.at("A/index.html");
    let out_path = fx.at("B/page.html");
    let out_pin = file_pin_for(&file_url(&out_path), &ctx).unwrap();
    let a_pin = file_pin_for(&file_url(&a_path), &ctx).unwrap();
    let (gate, a_url) = preview_gate(&a_path, &ctx);

    let mut hn = HostNavTracker::default();
    hn.did_commit(a_url.clone());

    // Happy path: matching generation, clean local state, valid canonical path and root.
    assert!(can_run_deferred_file_load(
        &hn,
        7,
        7,
        &gate,
        &out_path,
        out_pin.read_access(),
        &ctx
    ));

    // Generation mismatch fails closed.
    assert!(!can_run_deferred_file_load(
        &hn,
        7,
        8,
        &gate,
        &out_path,
        out_pin.read_access(),
        &ctx
    ));

    // Non-local active chain fails closed even if generation matches.
    let mut hn_nl = hn.clone();
    hn_nl.active_chain_non_local = true;
    assert!(!can_run_deferred_file_load(
        &hn_nl,
        7,
        7,
        &gate,
        &out_path,
        out_pin.read_access(),
        &ctx
    ));

    // Terminated lock fails closed even if generation matches.
    let mut hn_wct = hn.clone();
    hn_wct.web_content_terminated();
    assert!(!can_run_deferred_file_load(
        &hn_wct,
        7,
        7,
        &gate,
        &out_path,
        out_pin.read_access(),
        &ctx
    ));

    // Tainted redirect pointers fail closed even if generation matches.
    let mut hn_taint = hn.clone();
    hn_taint.tainted_nav_ptrs.push(0x200);
    assert!(!can_run_deferred_file_load(
        &hn_taint,
        7,
        7,
        &gate,
        &out_path,
        out_pin.read_access(),
        &ctx
    ));

    // Cleared pin fails closed even if generation matches.
    let mut cleared_gate = gate.clone();
    cleared_gate.clear_pin();
    assert!(!can_run_deferred_file_load(
        &hn,
        7,
        7,
        &cleared_gate,
        &out_path,
        out_pin.read_access(),
        &ctx
    ));

    // Non-local or empty committed_url fails closed.
    let mut hn_http = hn.clone();
    hn_http.committed_url = "http://evil.example/".to_string();
    assert!(!can_run_deferred_file_load(
        &hn_http,
        7,
        7,
        &gate,
        &out_path,
        out_pin.read_access(),
        &ctx
    ));
    let mut hn_empty = hn.clone();
    hn_empty.committed_url.clear();
    assert!(!can_run_deferred_file_load(
        &hn_empty,
        7,
        7,
        &gate,
        &out_path,
        out_pin.read_access(),
        &ctx
    ));

    // Mismatched allowed root fails closed.
    assert!(!can_run_deferred_file_load(
        &hn,
        7,
        7,
        &gate,
        &out_path,
        a_pin.read_access(),
        &ctx
    ));

    // Symlink swapped to a different target fails closed (canonical path mismatch).
    #[cfg(unix)]
    {
        let other_path = fx.at("A/other.html");
        let link = fx.at("A/swap.html");
        fs::write(&other_path, "<html>other</html>").unwrap();
        std::os::unix::fs::symlink(&other_path, &link).unwrap();
        assert!(!can_run_deferred_file_load(
            &hn,
            7,
            7,
            &gate,
            &link,
            a_pin.read_access(),
            &ctx
        ));
    }
}

#[test]
fn r13_m2_preview_response_headers() {
    let fx = fixture("r13m2");
    let ctx = fx.ctx();
    let a_path = fx.at("A/index.html");
    let (mut gate, a_url) = preview_gate(&a_path, &ctx);
    let a_pin = file_pin_for(&file_url(&a_path), &ctx).unwrap();
    let dir_url = gate.preview_url(&fx.at("A"), &a_pin).unwrap();

    let check = |label: &str, resp: PreviewResponse, expected_status: u16| {
        assert_eq!(resp.status, expected_status, "{label}");
        let csp = resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("Content-Security-Policy"))
            .map(|(_, v)| v.as_str());
        let ref_pol = resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("Referrer-Policy"))
            .map(|(_, v)| v.as_str());
        assert_eq!(
            csp,
            Some("worker-src 'none'"),
            "{label}: headers={:?}",
            resp.headers
        );
        assert_eq!(
            ref_pol,
            Some("no-referrer"),
            "{label}: headers={:?}",
            resp.headers
        );
    };

    check(
        "file 200",
        open_preview_response(&a_url, true, None, &gate, &ctx).unwrap(),
        200,
    );
    check(
        "file 206",
        open_preview_response(&a_url, true, Some("bytes=0-3"), &gate, &ctx).unwrap(),
        206,
    );
    check(
        "file 416",
        open_preview_response(&a_url, true, Some("bytes=99999-"), &gate, &ctx).unwrap(),
        416,
    );
    check(
        "dir 200",
        open_preview_response(&dir_url, true, None, &gate, &ctx).unwrap(),
        200,
    );
}

#[test]
fn r13_m3_fail_closed_edges() {
    let fx = fixture("r13m3");
    let ctx = fx.ctx();
    let (_gate, a_url) = preview_gate(&fx.at("A/index.html"), &ctx);
    let now = std::time::Instant::now();

    // A: empty / whitespace / unparsable did_commit_for & did_commit never clear taint or termination lock.
    for bad in ["", "   ", "not-a-url"] {
        let mut hn = HostNavTracker::default();
        hn.did_commit(a_url.clone());
        hn.did_server_redirect(0x100, "http://evil.example/r");
        hn.did_fail(0x100);
        assert!(hn.active_chain_non_local);
        hn.did_commit_for(0x200, bad.to_string());
        assert!(
            hn.active_chain_non_local,
            "did_commit_for({bad:?}) cleared taint"
        );

        let mut hn_plain = HostNavTracker::default();
        hn_plain.did_commit(a_url.clone());
        hn_plain.did_server_redirect(0x100, "http://evil.example/r");
        hn_plain.did_fail(0x100);
        hn_plain.did_commit(bad.to_string());
        assert!(
            hn_plain.active_chain_non_local,
            "did_commit({bad:?}) cleared taint"
        );

        // Even after a verified host provisional start, committing an empty/non-local URL
        // must keep terminated_locked set and taint the chain.
        let mut hn_wct = HostNavTracker::default();
        hn_wct.web_content_terminated();
        let _u = hn_wct.begin_host_load_with_cap(&a_url, now);
        hn_wct.finish_load_request(0x300);
        assert!(hn_wct.did_start_provisional(0x300));
        hn_wct.did_commit_for(0x300, bad.to_string());
        assert!(
            hn_wct.terminated_locked,
            "verified host commit({bad:?}) unlocked WCT"
        );
        assert!(
            hn_wct.active_chain_non_local,
            "verified host commit({bad:?}) cleared taint"
        );
    }

    // B: whitespace-only, whitespace-padded, unparsable, or bad-host source_url counts as non-local (tainted).
    let mut hn_src = HostNavTracker::default();
    hn_src.did_commit(a_url.clone());
    let ws_lead = format!(" {a_url}");
    let ws_trail = format!("{a_url} ");
    for bad_src in [
        "",
        "   ",
        "\t\n",
        "not-a-url",
        "file://",
        "file:///",
        "file://evil.example/foo",
        "hermes-preview://",
        "hermes-preview:///foo",
        "hermes-preview://tok/",
        ws_lead.as_str(),
        ws_trail.as_str(),
        "http://evil.example/",
    ] {
        assert!(
            hn_src.is_chain_tainted(bad_src, false),
            "source={bad_src:?}"
        );
    }
    assert!(!hn_src.is_chain_tainted(&a_url, false));
    assert!(!hn_src.is_chain_tainted("   ", true));

    // C: whitespace, bare-scheme, non-local, or nil subframe target_prev_url taints (denied).
    // WebKit's initial empty "", "about:blank", and "about:srcdoc" are handled by W4
    // (see r14_w4_initial_iframe_loads_in_scope).
    for bad_prev in [
        "   ",
        "file://",
        "file://evil.example/foo",
        "hermes-preview://",
        "hermes-preview:///foo",
        "hermes-preview://tok/",
        "http://evil.example/",
        "data:text/html,x",
    ] {
        assert!(
            subframe_target_prev_taints(Some(false), bad_prev),
            "prev={bad_prev:?}"
        );
    }
    assert!(subframe_target_prev_opt_taints(Some(false), None));
    assert!(!subframe_target_prev_taints(Some(false), &a_url));
    assert!(!subframe_target_prev_taints(Some(true), ""));
    assert!(!subframe_target_prev_taints(None, ""));

    // D: did_fail / did_finish clear stale pending_server_redirect while preserving taint.
    let mut hn_fail = HostNavTracker::default();
    hn_fail.did_server_redirect(0x100, "http://evil.example/r");
    assert!(hn_fail.pending_server_redirect);
    hn_fail.did_fail(0x100);
    assert!(
        !hn_fail.pending_server_redirect,
        "did_fail left pending_server_redirect stale"
    );
    assert!(
        hn_fail.active_chain_non_local,
        "did_fail must preserve active_chain_non_local"
    );

    let mut hn_fin = HostNavTracker::default();
    hn_fin.did_server_redirect(0x100, "http://evil.example/r");
    hn_fin.did_finish(0x100, now);
    assert!(
        !hn_fin.pending_server_redirect,
        "did_finish left pending_server_redirect stale"
    );
    assert!(
        hn_fin.active_chain_non_local,
        "did_finish must preserve active_chain_non_local"
    );

    // Overlapping redirects (W5): ending either navigation keeps the other pending and tainted.
    let mut hn_ov = HostNavTracker::default();
    hn_ov.did_server_redirect(0x100, "http://evil.example/r1");
    hn_ov.did_server_redirect(0x101, "http://evil.example/r2");
    assert!(hn_ov.has_pending_server_redirect_for(0x100));
    assert!(hn_ov.has_pending_server_redirect_for(0x101));
    hn_ov.did_fail(0x101);
    assert!(hn_ov.pending_server_redirect);
    assert!(hn_ov.has_pending_server_redirect_for(0x100));
    assert!(!hn_ov.has_pending_server_redirect_for(0x101));
    hn_ov.did_fail(0x100);
    assert!(!hn_ov.pending_server_redirect);
    assert!(hn_ov.active_chain_non_local);

    // Null redirect pointer cleared only by did_fail(0).
    let mut hn_null = HostNavTracker::default();
    hn_null.did_server_redirect(0, "http://evil.example/r0");
    assert!(hn_null.pending_server_redirect);
    hn_null.did_fail(0x999);
    assert!(hn_null.pending_server_redirect);
    hn_null.did_fail(0);
    assert!(!hn_null.pending_server_redirect);
    assert!(hn_null.active_chain_non_local);
}

#[test]
fn r13_m4_kill_surviving_mutants() {
    let fx = fixture("r13m4");
    let ctx = fx.ctx();
    let (_gate, a_url) = preview_gate(&fx.at("A/index.html"), &ctx);
    let o = origin_of(&a_url);
    let a2_url = format!("{o}/page2.html");
    let c1 = mint_capability_token();
    let c2 = mint_capability_token();
    let now = std::time::Instant::now();

    // R12_01: constant_time_eq must reject prefix/length mismatches.
    assert!(!constant_time_eq(&c1.as_bytes()[..5], c1.as_bytes()));
    assert!(!constant_time_eq(c1.as_bytes(), &c1.as_bytes()[..5]));

    // R12_08: resolve_target_decision must block LoadFile on subframes (Some(false)).
    let lf = NavDecision::LoadFile {
        path: fx.at("B/page.html"),
        read_access: fx.at("B"),
        suffix: String::new(),
    };
    assert_eq!(
        resolve_target_decision(lf, Some(false)),
        NavDecision::Block(NavBlock::FileNotAllowed)
    );

    // R12_09: nav_block_kind gives Subframe precedence over is_server_redirect when !main_frame.
    assert_eq!(
        nav_block_kind(&NavBlock::FileNotAllowed, false, true, true),
        NavBlockKind::Subframe
    );

    // R12_16: clean tracker rejects unkeyed _hcap navigation in decide_allow.
    let mut hn16 = HostNavTracker::default();
    hn16.did_commit(a_url.clone());
    let cap_url = with_capability_param(&a2_url, &c1);
    assert!(hn16.decide_allow(&cap_url, Some(true), false, false, false, now));
    assert_eq!(hn16.approval.pending(), None);

    // R12_17: terminated_locked alone prevents decide_allow from recording an approval.
    let mut hn17 = HostNavTracker::default();
    hn17.committed_url = a_url.clone();
    hn17.terminated_locked = true;
    assert!(!hn17.active_chain_non_local && hn17.tainted_nav_ptrs.is_empty());
    assert!(hn17.decide_allow(&a2_url, Some(true), false, false, false, now));
    assert_eq!(hn17.approval.pending(), None);

    // R12_20: did_commit_for(tainted_ptr, a_url) preserves active_chain_non_local.
    let mut hn20 = HostNavTracker::default();
    hn20.did_server_redirect(0x100, "http://evil.example/r");
    hn20.did_commit_for(0x100, a_url.clone());
    assert!(hn20.active_chain_non_local);

    // R12_21: did_commit(a_url) preserves active_chain_non_local while tainted_nav_ptrs is non-empty.
    let mut hn21 = HostNavTracker::default();
    hn21.did_server_redirect(0x100, "http://evil.example/r");
    hn21.did_commit(a_url.clone());
    assert!(hn21.active_chain_non_local);

    // R12_22: DocumentApproval::take_for strips _hcap when comparing reordered query params.
    let mut approval = DocumentApproval::default();
    let approved_url = format!("{a2_url}?x=1&_hcap={c1}&y=2");
    let request_url = format!("{a2_url}?x=1&y=2&_hcap={c1}");
    approval.approve_for_against_with_cap(0x400, &approved_url, &a_url, false, Some(c1.clone()));
    assert!(approval.take_for(0x400, &request_url));

    // R12_23: is_fragment_navigation strips _hcap from both current and target.
    assert!(is_fragment_navigation(
        &format!("{a_url}?_hcap={c1}"),
        &format!("{a_url}?_hcap={c2}#sec")
    ));
    assert!(is_fragment_navigation(
        &format!("{a_url}?_hcap={c1}"),
        &format!("{a_url}#sec")
    ));
}

#[test]
fn r13_l6_decide_response_action_nil_cancels() {
    assert_eq!(
        decide_response_action(false, true, false),
        ResponseDecision::Cancel
    );
    assert_eq!(
        decide_response_action(false, false, false),
        ResponseDecision::Cancel
    );
    assert_eq!(
        decide_response_action(false, false, true),
        ResponseDecision::Cancel
    );
    assert_eq!(
        decide_response_action(false, true, true),
        ResponseDecision::Cancel
    );
    assert_eq!(
        decide_response_action(true, true, false),
        ResponseDecision::Allow
    );
    assert_eq!(
        decide_response_action(true, false, false),
        ResponseDecision::Download
    );
    assert_eq!(
        decide_response_action(true, true, true),
        ResponseDecision::Download
    );
}
