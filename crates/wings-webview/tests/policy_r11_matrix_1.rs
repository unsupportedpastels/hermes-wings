//! Taint monotonicity, missing source fail-closed, and capability tokens.
#![cfg(unix)]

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

// ---------------------------------------------------------------------------
// Round 11 regression, mutant-kill, attack-matrix, and full-model fuzz tests
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn r11_setup_ab(
    fx: &Fx,
) -> (
    FileScopeContext,
    FileGate,
    PathBuf,
    PathBuf,
    PathBuf,
    String,
    String,
    String,
    String,
) {
    let ctx = fx.ctx();
    let a_path = fx.at("A/index.html");
    let a2_path = fx.at("A/page2.html");
    let b_path = fx.at("B/page.html");
    let out_path = fx.at("outside/secret.html");
    for p in [&a_path, &a2_path, &b_path, &out_path] {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "<h1>ok</h1>").unwrap();
    }
    let a_path = std::fs::canonicalize(&a_path).unwrap();
    let a2_path = std::fs::canonicalize(&a2_path).unwrap();
    let b_path = std::fs::canonicalize(&b_path).unwrap();
    let out_path = std::fs::canonicalize(&out_path).unwrap();
    let a_pin = file_pin_for(&file_url(&a_path), &ctx).unwrap();
    let b_pin = file_pin_for(&file_url(&b_path), &ctx).unwrap();
    let mut gate = FileGate::default();
    let a_url = gate.preview_url(&a_path, &a_pin).unwrap();
    let a2_url = gate.preview_url(&a2_path, &a_pin).unwrap();
    let b_url = gate.preview_url(&b_path, &b_pin).unwrap();
    gate.did_navigate(&a_url, &ctx);
    let out_url = file_url(&out_path);
    (
        ctx, gate, a_path, a2_path, out_path, a_url, a2_url, b_url, out_url,
    )
}

/// Mirror of `macos.rs` `decide_action` wiring (using real policy functions).
struct R11Action<'a> {
    url: &'a str,
    source_url: &'a str,
    target_prev_url: &'a str,
    target_is_main: Option<bool>,
    nav_type: isize, // -1=other, 0=link, 1=form, 2=back/fwd, 3=reload
    download: bool,
}

fn r11_macos_decide_action(
    hn: &mut HostNavTracker,
    gate: &FileGate,
    ctx: &FileScopeContext,
    action: &R11Action<'_>,
    now: std::time::Instant,
) -> NavDecision {
    let R11Action {
        url,
        source_url,
        target_prev_url,
        target_is_main,
        nav_type,
        download,
    } = *action;
    let main_frame = target_is_main.unwrap_or(true);
    let consumed_host_load = target_is_main == Some(true)
        && !download
        && hn.tainted_nav_ptrs.is_empty()
        && hn.matches_host_load_cap(url, now);
    let from_host = from_host_for_action(consumed_host_load, download);
    let chain_tainted = if consumed_host_load {
        !hn.tainted_nav_ptrs.is_empty()
    } else {
        hn.is_chain_tainted(source_url, from_host)
            || (target_is_main == Some(false) && is_non_local_scheme(target_prev_url))
    };
    let req = NavRequest {
        url,
        main_frame,
        from_host,
        download,
    };
    let raw = decide_navigation_in_chain(&req, gate, ctx, chain_tainted);
    let dec = resolve_target_decision(raw, target_is_main);
    match &dec {
        NavDecision::Allow => {
            let _ = hn.decide_allow(
                url,
                target_is_main,
                from_host,
                consumed_host_load,
                nav_type == 3,
                now,
            );
        }
        NavDecision::Download | NavDecision::Block(_) => {
            hn.decide_non_allow(from_host);
        }
        NavDecision::LoadFile { .. } => {}
    }
    dec
}

/// B1: taint is monotonic across blocked back/forward (2) and reload (3),
/// `begin_host_load` supersession (A13), `web_content_terminated` (A14),
/// unrelated `did_fail` (A15), superseding main-frame `decide_allow`, and
/// `finish_load_request(0)`.
#[cfg(unix)]
#[test]
fn r11_b1_taint_monotonic_back_forward_reload_and_chain_events() {
    let fx = fixture("r11-b1");
    let (ctx, gate, _a_path, _a2_path, _out_path, a_url, _a2_url, b_url, out_url) =
        r11_setup_ab(&fx);
    let t0 = std::time::Instant::now();

    // A8: back/forward (2) and reload (3) are NEVER from_host and blocked
    // decide_non_allow(true) never clears active_chain_non_local or tainted_nav_ptrs.
    assert!(!from_host_for_action(false, false));
    assert!(from_host_for_action(true, false));
    assert!(!from_host_for_action(true, true));
    for nt in [2isize, 3isize] {
        let mut hn = HostNavTracker::default();
        hn.did_commit(a_url.clone());
        assert_eq!(
            r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: "http://evil.example/",
                    source_url: &a_url,
                    target_prev_url: "",
                    target_is_main: Some(true),
                    nav_type: 0,
                    download: false
                },
                t0
            ),
            NavDecision::Allow
        );
        hn.did_server_redirect(0x200, &out_url);
        for tgt in [out_url.as_str(), a_url.as_str(), b_url.as_str()] {
            let d = r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: tgt,
                    source_url: &a_url,
                    target_prev_url: "",
                    target_is_main: Some(true),
                    nav_type: nt,
                    download: false,
                },
                t0,
            );
            assert_eq!(
                d,
                NavDecision::Block(NavBlock::FileNotAllowed),
                "nt={nt} tgt={tgt}"
            );
            assert!(hn.active_chain_non_local, "taint cleared by nt={nt}");
            assert_eq!(
                hn.tainted_nav_ptrs,
                vec![0x200],
                "tainted ptr cleared by nt={nt}"
            );
        }
        // Even calling decide_non_allow(true) directly preserves taint.
        hn.decide_non_allow(true);
        assert!(hn.active_chain_non_local);
        assert_eq!(hn.tainted_nav_ptrs, vec![0x200]);
        assert_eq!(
            r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: &out_url,
                    source_url: &a_url,
                    target_prev_url: "",
                    target_is_main: Some(true),
                    nav_type: -1,
                    download: false
                },
                t0
            ),
            NavDecision::Block(NavBlock::FileNotAllowed)
        );
    }

    // A8 after committing http://evil.example/: history back to preview URL is blocked.
    {
        let mut hn = HostNavTracker::default();
        let mut g_http = gate.clone();
        g_http.did_navigate("http://evil.example/", &ctx);
        hn.did_commit("http://evil.example/".to_string());
        assert_eq!(
            r11_macos_decide_action(
                &mut hn,
                &g_http,
                &ctx,
                &R11Action {
                    url: &a_url,
                    source_url: "http://evil.example/",
                    target_prev_url: "",
                    target_is_main: Some(true),
                    nav_type: 2,
                    download: false
                },
                t0
            ),
            NavDecision::Block(NavBlock::FileNotAllowed)
        );
    }

    // A13: begin_host_load(B) mid-redirect preserves nav1 taint.
    {
        let mut hn = HostNavTracker::default();
        hn.did_commit(a_url.clone());
        assert_eq!(
            r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: "http://evil.example/slow-redir",
                    source_url: &a_url,
                    target_prev_url: "",
                    target_is_main: Some(true),
                    nav_type: 0,
                    download: false
                },
                t0
            ),
            NavDecision::Allow
        );
        hn.did_server_redirect(0x700, &out_url);
        let _b_cap = hn.begin_host_load_with_cap(&b_url, t0);
        hn.finish_load_request(0x701);
        assert!(hn.active_chain_non_local);
        assert_eq!(hn.tainted_nav_ptrs, vec![0x700]);
        assert_eq!(
            r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: &out_url,
                    source_url: &a_url,
                    target_prev_url: "",
                    target_is_main: Some(true),
                    nav_type: -1,
                    download: false
                },
                t0
            ),
            NavDecision::Block(NavBlock::FileNotAllowed)
        );
    }

    // A14: web_content_terminated() mid-redirect preserves taint and latches terminated_locked.
    {
        let mut hn = HostNavTracker::default();
        hn.did_commit(a_url.clone());
        assert_eq!(
            r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: "http://evil.example/redir",
                    source_url: &a_url,
                    target_prev_url: "",
                    target_is_main: Some(true),
                    nav_type: 0,
                    download: false
                },
                t0
            ),
            NavDecision::Allow
        );
        hn.did_server_redirect(0x800, &out_url);
        hn.web_content_terminated();
        assert!(hn.terminated_locked);
        assert!(hn.active_chain_non_local);
        assert_eq!(hn.tainted_nav_ptrs, vec![0x800]);
        assert_eq!(
            r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: &out_url,
                    source_url: &a_url,
                    target_prev_url: "",
                    target_is_main: Some(true),
                    nav_type: -1,
                    download: false
                },
                t0
            ),
            NavDecision::Block(NavBlock::FileNotAllowed)
        );
        // Even without prior redirect, termination locks out local loads until verified host commit.
        let mut hn2 = HostNavTracker::default();
        hn2.did_commit(a_url.clone());
        hn2.web_content_terminated();
        assert!(hn2.terminated_locked);
        assert_eq!(
            r11_macos_decide_action(
                &mut hn2,
                &gate,
                &ctx,
                &R11Action {
                    url: &out_url,
                    source_url: &a_url,
                    target_prev_url: "",
                    target_is_main: Some(true),
                    nav_type: -1,
                    download: false
                },
                t0
            ),
            NavDecision::Block(NavBlock::FileNotAllowed)
        );
        // Unverified commit does not unlock terminated_locked.
        hn2.did_commit_for(0xBAD, a_url.clone());
        assert!(hn2.terminated_locked);
        // Verified host load commit unlocks terminated_locked.
        let b_cap = hn2.begin_host_load_with_cap(&b_url, t0);
        hn2.finish_load_request(0x810);
        assert_eq!(
            r11_macos_decide_action(
                &mut hn2,
                &gate,
                &ctx,
                &R11Action {
                    url: &b_cap,
                    source_url: &a_url,
                    target_prev_url: "",
                    target_is_main: Some(true),
                    nav_type: -1,
                    download: false
                },
                t0
            ),
            NavDecision::Allow
        );
        assert!(hn2.did_start_provisional(0x810));
        assert!(hn2.take_approved_document_cap(&b_cap, t0));
        hn2.did_commit_for(0x810, b_url.clone());
        assert!(!hn2.terminated_locked);
        assert!(!hn2.active_chain_non_local);
    }

    // A15: unrelated did_fail(0x999) mid-redirect preserves tainted ptr and active_chain_non_local.
    {
        let mut hn = HostNavTracker::default();
        hn.did_commit(a_url.clone());
        assert_eq!(
            r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: "http://evil.example/redir",
                    source_url: &a_url,
                    target_prev_url: "",
                    target_is_main: Some(true),
                    nav_type: 0,
                    download: false
                },
                t0
            ),
            NavDecision::Allow
        );
        hn.did_server_redirect(0x900, &out_url);
        hn.did_fail(0x999);
        assert!(hn.active_chain_non_local);
        assert_eq!(hn.tainted_nav_ptrs, vec![0x900]);
        assert_eq!(
            r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: &out_url,
                    source_url: &a_url,
                    target_prev_url: "",
                    target_is_main: Some(true),
                    nav_type: -1,
                    download: false
                },
                t0
            ),
            NavDecision::Block(NavBlock::FileNotAllowed)
        );
        // Matching did_fail drops only 0x900 from tainted_nav_ptrs; active_chain_non_local stays true.
        hn.did_fail(0x900);
        assert!(hn.tainted_nav_ptrs.is_empty());
        assert!(hn.active_chain_non_local);
    }

    // Superseding main-frame decide_allow and finish_load_request(0) preserve taint.
    {
        let mut hn = HostNavTracker::default();
        hn.did_commit(a_url.clone());
        hn.did_server_redirect(0xA00, &out_url);
        assert!(hn.decide_allow("about:blank", Some(true), false, false, false, t0));
        assert!(hn.active_chain_non_local);
        assert_eq!(hn.tainted_nav_ptrs, vec![0xA00]);
        hn.finish_load_request(0);
        assert!(hn.active_chain_non_local);
        assert_eq!(hn.tainted_nav_ptrs, vec![0xA00]);
    }
}

/// B2: fail closed on empty/nil source URL (A6) and empty/nil mainDocumentURL (A11b).
#[cfg(unix)]
#[test]
fn r11_b2_fail_closed_on_missing_source_and_main_document_url() {
    let fx = fixture("r11-b2");
    let (ctx, gate, _a_path, _a2_path, _out_path, a_url, _a2_url, b_url, out_url) =
        r11_setup_ab(&fx);
    let t0 = std::time::Instant::now();

    let mut hn = HostNavTracker::default();
    hn.did_commit(a_url.clone());
    assert!(
        hn.is_chain_tainted("", false),
        "empty source_url must be non-local when !from_host"
    );
    assert!(
        !hn.is_chain_tainted("", true),
        "fresh host load may have empty source_url"
    );
    assert_eq!(
        r11_macos_decide_action(
            &mut hn,
            &gate,
            &ctx,
            &R11Action {
                url: &out_url,
                source_url: "",
                target_prev_url: "",
                target_is_main: Some(true),
                nav_type: -1,
                download: false
            },
            t0
        ),
        NavDecision::Block(NavBlock::FileNotAllowed),
        "A6: empty source_url to file: must be blocked"
    );

    // A11b: empty/nil or mismatched mainDocumentURL fails closed.
    assert!(!scheme_task_main_doc_ok("", &b_url));
    assert!(!scheme_task_main_doc_ok(&a_url, &b_url));
    assert!(scheme_task_main_doc_ok(&b_url, &b_url));
    assert!(scheme_task_main_doc_ok(&b_url, &format!("{b_url}#sec")));
}

/// B3: host-minted 256-bit OS-CSPRNG capability tokens, constant-time compare,
/// single use, no same-origin `approval_nav_ptr = 0` wildcard, A11c fetch defense,
/// and `display_url` stripping.
#[cfg(unix)]
#[test]
fn r11_b3_capability_token_and_same_origin_host_binding() {
    let fx = fixture("r11-b3");
    let (ctx, gate, a_path, _a2_path, _out_path, a_url, a2_url, b_url, _out_url) =
        r11_setup_ab(&fx);
    let t0 = std::time::Instant::now();

    // Token format and uniqueness.
    let c1 = mint_capability_token();
    let c2 = mint_capability_token();
    assert_eq!(c1.len(), 64);
    assert!(
        c1.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    assert_ne!(c1, c2);
    assert!(constant_time_eq(c1.as_bytes(), c1.as_bytes()));
    assert!(!constant_time_eq(c1.as_bytes(), c2.as_bytes()));
    assert!(!constant_time_eq(b"short", c1.as_bytes()));

    // Query helper round-trips and parameter-pollution refusal.
    let plain = "hermes-preview://t/s/a.html";
    let with_q = "hermes-preview://t/s/a.html?k=v#sec";
    assert_eq!(
        with_capability_param(plain, &c1),
        format!("{plain}?_hcap={c1}")
    );
    assert_eq!(
        with_capability_param(with_q, &c1),
        format!("hermes-preview://t/s/a.html?k=v&_hcap={c1}#sec")
    );
    assert_eq!(
        strip_capability_param(&with_capability_param(plain, &c1)),
        plain
    );
    assert_eq!(
        strip_capability_param(&with_capability_param(with_q, &c1)),
        with_q
    );
    assert_eq!(
        extract_capability_param(&format!("{plain}?_hcap={c1}&_hcap={c2}")),
        None
    );
    assert_eq!(extract_capability_param(&format!("{plain}?_hcap=")), None);
    assert_eq!(extract_capability_param(&format!("{plain}?_hcap")), None);
    let replaced = with_capability_param(&format!("{plain}?_hcap={c1}"), &c2);
    assert_eq!(extract_capability_param(&replaced), Some(c2.as_str()));

    // display_url strips _hcap while keeping real query params and fragment.
    let disp = gate.display_url(&with_capability_param(&format!("{a_url}?id=7#top"), &c1));
    assert!(!disp.contains("_hcap"));
    assert!(!disp.contains(&c1));
    assert!(disp.ends_with("/A/index.html?id=7#top"));

    // A11c: committed page A doing fetch(a_url) (even with matching mainDocumentURL)
    // cannot consume or destroy a host reload approval bearing a fresh capability.
    let mut hn = HostNavTracker::default();
    hn.did_commit(a_url.clone());
    let reload_url = hn.begin_host_load_with_cap(&a_url, t0);
    let reload_cap = extract_capability_param(&reload_url).unwrap().to_string();
    hn.finish_load_request(0x500);
    assert!(!hn.matches_host_load_cap(&a_url, t0));
    assert!(!hn.matches_host_load_cap(&with_capability_param(&a_url, &c1), t0));
    assert!(hn.matches_host_load_cap(&reload_url, t0));
    assert!(hn.decide_allow(&reload_url, Some(true), true, true, false, t0));
    assert!(hn.approval_bound_to_host_nav);
    assert_eq!(hn.approval_nav_ptr, 0x500);
    assert!(
        !hn.take_approved_document_cap(&reload_url, t0),
        "must fail before provisional"
    );
    assert!(hn.did_start_provisional(0x500));
    // Forged fetches: bare URL, wrong cap, duplicate cap, null nav_ptr, wrong nav_ptr.
    assert!(!hn.take_approved_document_cap(&a_url, t0));
    assert!(!hn.take_approved_document_cap(&with_capability_param(&a_url, &c1), t0));
    assert!(!hn.take_approved_document_cap(&format!("{a_url}?_hcap={reload_cap}&_hcap={c1}"), t0));
    assert!(!hn.take_approved_document_for(0, &reload_url, t0));
    assert!(!hn.take_approved_document_for(0x999, &reload_url, t0));
    // Genuine host scheme task consumes it once.
    assert!(hn.take_approved_document_cap(&reload_url, t0));
    assert!(
        !hn.take_approved_document_cap(&reload_url, t0),
        "single use"
    );

    // Same-origin A -> A2 host load binds host_nav_ptr (no 0 wildcard).
    let mut hn = HostNavTracker::default();
    hn.did_commit(a_url.clone());
    let a2_cap = hn.begin_host_load_with_cap(&a2_url, t0);
    hn.finish_load_request(0x510);
    assert!(hn.decide_allow(&a2_cap, Some(true), true, true, false, t0));
    assert!(hn.approval_bound_to_host_nav);
    assert_eq!(hn.approval_nav_ptr, 0x510);
    assert!(!hn.take_approved_document_for(0, &a2_cap, t0));
    assert!(hn.did_start_provisional(0x510));
    assert!(hn.take_approved_document_cap(&a2_cap, t0));

    // Unkeyed approval (no capability token) is always rejected by take_approved_document_cap.
    let mut hn = HostNavTracker::default();
    hn.did_commit(a_url.clone());
    assert!(hn.decide_allow(&b_url, Some(true), false, false, false, t0));
    assert!(!hn.take_approved_document_cap(&b_url, t0));

    // Same-origin directory link without from_host routes through LoadFile so it gets a cap.
    let a_dir = fx.at("A");
    let a_pin = file_pin_for(&file_url(&a_path), &ctx).unwrap();
    let mut g2 = gate.clone();
    let dir_url = g2.preview_url(&a_dir, &a_pin).unwrap();
    assert!(matches!(
        decide_navigation_in_chain(
            &NavRequest { url: &dir_url, main_frame: true, from_host: false, download: false },
            &g2, &ctx, false,
        ),
        NavDecision::LoadFile { path, .. } if path == std::fs::canonicalize(&a_dir).unwrap()
    ));
}

/// B4 / A5: local `target=_blank` `file:` and `hermes-preview:` links are
/// denied (matching Hermes Desktop (`window-open-policy.ts:46-58`)) and never navigate
/// the current tab.
#[cfg(unix)]
#[test]
fn r11_b4_local_target_blank_file_link_denied() {
    let fx = fixture("r11-b4");
    let (ctx, gate, _a_path, _a2_path, _out_path, a_url, _a2_url, b_url, out_url) =
        r11_setup_ab(&fx);
    let t0 = std::time::Instant::now();

    let mut hn = HostNavTracker::default();
    hn.did_commit(a_url.clone());
    assert_eq!(
        r11_macos_decide_action(
            &mut hn,
            &gate,
            &ctx,
            &R11Action {
                url: &out_url,
                source_url: &a_url,
                target_prev_url: "",
                target_is_main: None,
                nav_type: 0,
                download: false
            },
            t0
        ),
        NavDecision::Block(NavBlock::FileNotAllowed),
        "A5: target=_blank file: link must be denied"
    );
    assert_eq!(
        r11_macos_decide_action(
            &mut hn,
            &gate,
            &ctx,
            &R11Action {
                url: &b_url,
                source_url: &a_url,
                target_prev_url: "",
                target_is_main: None,
                nav_type: 0,
                download: false
            },
            t0
        ),
        NavDecision::Block(NavBlock::FileNotAllowed),
        "A5: target=_blank cross-pin preview link must be denied"
    );
    assert_eq!(describe_denied_url(&out_url), "file:");
    // Popup to http:// still goes to create_web_view (denied there) without tainting main frame.
    assert_eq!(
        r11_macos_decide_action(
            &mut hn,
            &gate,
            &ctx,
            &R11Action {
                url: "http://evil.example/",
                source_url: &a_url,
                target_prev_url: "",
                target_is_main: None,
                nav_type: -1,
                download: false
            },
            t0
        ),
        NavDecision::Allow
    );
    assert!(!hn.active_chain_non_local);
}
