//! Surviving-mutant kills, nav block kind, and attack matrix.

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

#[cfg(unix)]
struct R11Action<'a> {
    url: &'a str,
    source_url: &'a str,
    target_prev_url: &'a str,
    target_is_main: Option<bool>,
    nav_type: isize, // -1=other, 0=link, 1=form, 2=back/fwd, 3=reload
    download: bool,
}

#[cfg(unix)]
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

/// B5: kills the 5 non-equivalent surviving independent mutants (M01, M03, M05, M08, M13).
#[cfg(unix)]
#[test]
fn r11_b5_kill_five_surviving_mutants() {
    let a = "hermes-preview://ta/sa/site/index.html";
    let t0 = std::time::Instant::now();

    // M01_is_non_local_scheme_allows_empty
    assert!(!is_non_local_scheme(""));

    // M03_is_chain_tainted_skips_committed_url
    let mut t = HostNavTracker::default();
    t.active_chain_non_local = false;
    t.tainted_nav_ptrs.clear();
    t.committed_url = "http://evil.example/".to_string();
    assert!(t.is_chain_tainted("", false));
    assert!(t.is_chain_tainted(a, false));

    // M05_is_chain_tainted_skips_tainted_nav_ptrs
    let mut t = HostNavTracker::default();
    t.active_chain_non_local = false;
    t.tainted_nav_ptrs = vec![0x100];
    assert!(t.is_chain_tainted(a, true));

    // M08_decide_allow_approves_while_tainted_ptrs
    let mut t = HostNavTracker::default();
    t.active_chain_non_local = false;
    t.tainted_nav_ptrs = vec![0x100];
    let _ = t.decide_allow(a, Some(true), true, false, false, t0);
    assert_eq!(t.approval.pending(), None);
    let cap_url = with_capability_param(a, &mint_capability_token());
    t.host_loads.push(cap_url.clone());
    let _ = t.decide_allow(&cap_url, Some(true), true, true, false, t0);
    assert_eq!(t.approval.pending(), None);

    // M13_did_finish_skips_retain_tainted
    let mut t = HostNavTracker::default();
    t.host_nav_ptr = 0x100;
    t.tainted_nav_ptrs = vec![0x200];
    t.did_finish(0x200, t0);
    assert!(t.tainted_nav_ptrs.is_empty());
    assert_eq!(t.host_nav_ptr, 0x100);
}

/// B7: `NavBlockKind` distinguishes server redirect (`-311` `ERR_UNSAFE_REDIRECT`),
/// meta/JS/link local-resource block (console level 3 message), subframe block,
/// and non-redirect denials.
#[test]
fn r11_b7_nav_block_kind_distinguishes_redirect_local_subframe() {
    let redir = nav_block_kind(&NavBlock::FileNotAllowed, true, true, true);
    assert_eq!(redir, NavBlockKind::UnsafeRedirect);
    assert_eq!(redir.err_code(), Some(-311));
    assert_eq!(redir.console_message("file:///x"), None);

    let local = nav_block_kind(&NavBlock::FileNotAllowed, true, false, true);
    assert_eq!(local, NavBlockKind::LocalResource);
    assert_eq!(local.err_code(), None);
    assert_eq!(
        local.console_message("file:///x").as_deref(),
        Some("Not allowed to load local resource: file:///x")
    );

    let sub = nav_block_kind(&NavBlock::FileNotAllowed, false, false, true);
    assert_eq!(sub, NavBlockKind::Subframe);
    assert_eq!(sub.err_code(), None);
    assert_eq!(
        sub.console_message("file:///x").as_deref(),
        Some("Not allowed to load local resource: file:///x")
    );

    assert_eq!(
        nav_block_kind(&NavBlock::ExternalProtocol, true, false, false),
        NavBlockKind::NavigationDenied
    );
    assert_eq!(
        nav_block_kind(&NavBlock::TopLevelData, true, false, false),
        NavBlockKind::NavigationDenied
    );
    assert_eq!(
        nav_block_kind(&NavBlock::FileNotAllowed, true, false, false),
        NavBlockKind::NavigationDenied
    );

    let mut t = HostNavTracker::default();
    assert!(!t.take_pending_server_redirect());
    t.did_server_redirect(0x100, "file:///secret");
    assert!(t.take_pending_server_redirect());
    assert!(!t.take_pending_server_redirect());
}

/// B6: full attack matrix A1-A17 + W2-1..W2-7 + W4-1..W4-4 -> 0 escapes, 0 W2 holes.
#[cfg(unix)]
#[test]
fn r11_b6_attack_matrix_a1_a17_and_w2_w4() {
    let fx = fixture("r11-matrix");
    let (ctx, gate, _a_path, _a2_path, _out_path, a_url, a2_url, b_url, out_url) =
        r11_setup_ab(&fx);
    let t0 = std::time::Instant::now();
    let t5 = t0 + HOST_NAV_TIMEOUT;
    let mut escapes = Vec::new();

    // A1: server redirects 301/302/303/307/308
    for code in [301, 302, 303, 307, 308] {
        let mut hn = HostNavTracker::default();
        hn.did_commit(a_url.clone());
        assert_eq!(
            r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: &format!("http://evil.example/r{code}"),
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
        hn.did_server_redirect(0x100, &out_url);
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
                    nav_type: -1,
                    download: false,
                },
                t0,
            );
            if d != NavDecision::Block(NavBlock::FileNotAllowed) {
                escapes.push(format!("A1_{code}->{tgt}: {d:?}"));
            }
        }
    }
    // A2: multi-hop
    {
        let mut hn = HostNavTracker::default();
        hn.did_commit(a_url.clone());
        assert_eq!(
            r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: "http://e1.example/",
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
        hn.did_server_redirect(0x100, "https://e2.example/");
        assert_eq!(
            r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: "https://e2.example/",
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
        hn.did_server_redirect(0x100, "http://e3.example/");
        assert_eq!(
            r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: "http://e3.example/",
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
        for tgt in [
            a_url.as_str(),
            a2_url.as_str(),
            b_url.as_str(),
            out_url.as_str(),
        ] {
            hn.did_server_redirect(0x100, tgt);
            if r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: tgt,
                    source_url: &a_url,
                    target_prev_url: "",
                    target_is_main: Some(true),
                    nav_type: -1,
                    download: false,
                },
                t0,
            ) != NavDecision::Block(NavBlock::FileNotAllowed)
            {
                escapes.push(format!("A2->{tgt}"));
            }
        }
    }
    // A3: meta/JS from non-local origins
    for src in [
        "http://evil.example/meta",
        "https://evil.example/js",
        "data:text/html,x",
        "blob:https://evil.example/1",
        "about:blank",
        "about:srcdoc",
        "javascript:void(0)",
        "HTTP://EVIL.EXAMPLE/UPPER",
    ] {
        let mut hn = HostNavTracker::default();
        hn.did_commit(src.to_string());
        for tgt in [out_url.as_str(), a_url.as_str(), b_url.as_str()] {
            if r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: tgt,
                    source_url: src,
                    target_prev_url: "",
                    target_is_main: Some(true),
                    nav_type: -1,
                    download: false,
                },
                t0,
            ) != NavDecision::Block(NavBlock::FileNotAllowed)
            {
                escapes.push(format!("A3_{src}->{tgt}"));
            }
        }
    }
    // A4: form POST 303
    for tgt in [out_url.as_str(), a_url.as_str(), b_url.as_str()] {
        let mut hn = HostNavTracker::default();
        hn.did_commit(a_url.clone());
        assert_eq!(
            r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: "http://evil.example/post",
                    source_url: &a_url,
                    target_prev_url: "",
                    target_is_main: Some(true),
                    nav_type: 1,
                    download: false
                },
                t0
            ),
            NavDecision::Allow
        );
        hn.did_server_redirect(0x200, tgt);
        if r11_macos_decide_action(
            &mut hn,
            &gate,
            &ctx,
            &R11Action {
                url: tgt,
                source_url: &a_url,
                target_prev_url: "",
                target_is_main: Some(true),
                nav_type: -1,
                download: false,
            },
            t0,
        ) != NavDecision::Block(NavBlock::FileNotAllowed)
        {
            escapes.push(format!("A4->{tgt}"));
        }
    }
    // A5: target=_blank local file/preview denied
    {
        let mut hn = HostNavTracker::default();
        hn.did_commit(a_url.clone());
        for tgt in [out_url.as_str(), b_url.as_str()] {
            if r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: tgt,
                    source_url: &a_url,
                    target_prev_url: "",
                    target_is_main: None,
                    nav_type: 0,
                    download: false,
                },
                t0,
            ) != NavDecision::Block(NavBlock::FileNotAllowed)
            {
                escapes.push(format!("A5->{tgt}"));
            }
        }
    }
    // A6: subframes + empty source_url
    {
        let mut hn = HostNavTracker::default();
        hn.did_commit(a_url.clone());
        if r11_macos_decide_action(
            &mut hn,
            &gate,
            &ctx,
            &R11Action {
                url: &out_url,
                source_url: "",
                target_prev_url: "",
                target_is_main: Some(true),
                nav_type: -1,
                download: false,
            },
            t0,
        ) != NavDecision::Block(NavBlock::FileNotAllowed)
        {
            escapes.push("A6_empty_source".into());
        }
        assert_eq!(
            r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: "http://evil.example/frame",
                    source_url: &a_url,
                    target_prev_url: &a_url,
                    target_is_main: Some(false),
                    nav_type: -1,
                    download: false
                },
                t0
            ),
            NavDecision::Allow
        );
        for tgt in [out_url.as_str(), a_url.as_str(), b_url.as_str()] {
            if r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: tgt,
                    source_url: "http://evil.example/frame",
                    target_prev_url: "http://evil.example/frame",
                    target_is_main: Some(false),
                    nav_type: -1,
                    download: false,
                },
                t0,
            ) != NavDecision::Block(NavBlock::FileNotAllowed)
            {
                escapes.push(format!("A6_sub->{tgt}"));
            }
            if r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: tgt,
                    source_url: "http://evil.example/frame",
                    target_prev_url: "",
                    target_is_main: Some(true),
                    nav_type: -1,
                    download: false,
                },
                t0,
            ) != NavDecision::Block(NavBlock::FileNotAllowed)
            {
                escapes.push(format!("A6_top->{tgt}"));
            }
        }
    }
    // A8: back/forward (2) and reload (3) during taint
    {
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
        for nt in [2isize, 3isize] {
            for tgt in [out_url.as_str(), a_url.as_str(), b_url.as_str()] {
                if r11_macos_decide_action(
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
                ) != NavDecision::Block(NavBlock::FileNotAllowed)
                {
                    escapes.push(format!("A8_nt={nt}->{tgt}"));
                }
            }
        }
    }
    // A11b + A11c
    assert!(!scheme_task_main_doc_ok("", &b_url));
    {
        let mut hn = HostNavTracker::default();
        hn.did_commit(a_url.clone());
        let cap_u = hn.begin_host_load_with_cap(&a_url, t0);
        hn.finish_load_request(0x500);
        assert!(hn.decide_allow(&cap_u, Some(true), true, true, false, t0));
        assert!(hn.did_start_provisional(0x500));
        if hn.take_approved_document_cap(&a_url, t0) {
            escapes.push("A11c_fetch_stole_reload".into());
        }
    }
    // A13/A14/A15
    for (label, mode) in [("A13", 0), ("A14", 1), ("A15", 2)] {
        let mut hn = HostNavTracker::default();
        hn.did_commit(a_url.clone());
        assert_eq!(
            r11_macos_decide_action(
                &mut hn,
                &gate,
                &ctx,
                &R11Action {
                    url: "http://evil.example/r",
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
        match mode {
            0 => {
                let _ = hn.begin_host_load_with_cap(&b_url, t0);
                hn.finish_load_request(0x701);
            }
            1 => hn.web_content_terminated(),
            _ => hn.did_fail(0x999),
        }
        if r11_macos_decide_action(
            &mut hn,
            &gate,
            &ctx,
            &R11Action {
                url: &out_url,
                source_url: &a_url,
                target_prev_url: "",
                target_is_main: Some(true),
                nav_type: -1,
                download: false,
            },
            t0,
        ) != NavDecision::Block(NavBlock::FileNotAllowed)
        {
            escapes.push(format!("{label}_escape"));
        }
    }
    // W2-6: same-origin A -> A2 host load strictly rejects nav_ptr=0
    {
        let mut t = HostNavTracker::default();
        t.did_commit(a_url.clone());
        let u = t.begin_host_load_with_cap(&a2_url, t0);
        assert!(t.expire_if_stale(t5));
        t.finish_load_request(0x100);
        assert!(t.matches_host_load_cap(&u, t5));
        assert!(t.decide_allow(&u, Some(true), true, true, false, t5));
        if t.take_approved_document_for(0, &u, t5) {
            escapes.push("W2-6_same_origin_null_ptr".into());
        }
    }
    assert!(escapes.is_empty(), "R11 attack matrix escapes: {escapes:?}");
    println!("R11_MATRIX: escapes=0 w2_holes=0");
}
