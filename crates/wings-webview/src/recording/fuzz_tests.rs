use super::tests::{recording, site};
use super::*;

/// Round 7 (decisions 1 & 4): 2,000-sequence deterministic fuzz over
/// `RecordingWebView` proving 0 violations across stuck in-flight state,
/// stale `host_loads`, approval leaks, cross-pin subresource reads, and
/// post-reset fragment navigation liveness.
#[test]
fn mock_fuzz_2000_sequences_zero_violations() {
    let dir = site("r7-fuzz");
    let files = [
        dir.join("site/index.html"),
        dir.join("site/sub/page.html"),
        dir.join("other/page.html"),
    ];
    let suffixes = ["", "?id=3", "#part", "?id=3#part"];
    let mut seed: u64 = 0xB1_07_F0_0D_20_26_12_17;
    let next = |s: &mut u64| -> u64 {
        let mut x = *s;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *s = x;
        x
    };
    let mut violations = Vec::new();
    for seq in 0..2000usize {
        let (mut wv, _, _) = recording(None);
        let mut now = std::time::Instant::now();
        let mut last_pending: Option<String> = None;
        let mut site_origin: Option<String> = None;
        let mut other_origin: Option<String> = None;
        for step in 0..25usize {
            let op = next(&mut seed) % 14;
            let reset_expected = match op {
                0 => {
                    let f = &files[(next(&mut seed) as usize) % files.len()];
                    let suf = suffixes[(next(&mut seed) as usize) % suffixes.len()];
                    last_pending = wv.begin_host_file_load_at(f, suf, now).ok();
                    if let Some(ref u) = last_pending {
                        if f.ends_with("site/index.html") {
                            site_origin = Some(u.rsplit_once('/').unwrap().0.to_string());
                        } else if f.ends_with("other/page.html") {
                            other_origin = Some(u.rsplit_once('/').unwrap().0.to_string());
                        }
                    }
                    false
                }
                1 => {
                    if let Some(u) = last_pending.take() {
                        let _ = wv.finish_host_file_load_at(&u, now);
                        true // both refusal and commit clear all in-flight state
                    } else {
                        false
                    }
                }
                2 => {
                    wv.stop();
                    last_pending = None;
                    true
                }
                3 => {
                    wv.reload();
                    last_pending = None;
                    true
                }
                4 => {
                    let _ = wv.load_url("https://example.com/");
                    last_pending = None;
                    true
                }
                5 => {
                    wv.load_html("<p>x</p>");
                    last_pending = None;
                    true
                }
                6 => {
                    wv.go_back();
                    last_pending = None;
                    true
                }
                7 => {
                    wv.go_forward();
                    last_pending = None;
                    true
                }
                8 => {
                    wv.simulate_web_content_terminated();
                    last_pending = None;
                    true
                }
                9 => {
                    let target = match next(&mut seed) % 4 {
                        0 => "https://nav.example/",
                        1 => "about:blank",
                        2 => "data:text/html,hi",
                        _ => "blob:https://nav.example/123",
                    };
                    let d = wv.simulate_page_navigation_at(target, true, false, now);
                    if d == NavDecision::Allow {
                        last_pending = None;
                        true
                    } else {
                        false
                    }
                }
                10 => {
                    // Fragment nav on committed doc.
                    let cur = wv.committed_url();
                    if !cur.is_empty() {
                        let base = cur.split('#').next().unwrap();
                        let (before_in_flight, locked) = {
                            let mut r = wv.inner.lock().unwrap();
                            (r.nav.is_host_load_in_flight(now), r.nav.terminated_locked)
                        };
                        let frag = format!("{base}#s{step}");
                        let dec = wv.simulate_page_navigation_at(&frag, true, false, now);
                        if locked && policy::is_local_scheme(&frag) {
                            if dec != NavDecision::Block(policy::NavBlock::FileNotAllowed) {
                                violations.push(format!("seq={seq} step={step}: local fragment allowed while terminated_locked"));
                            }
                        } else if !before_in_flight && wv.committed_url() != frag {
                            violations.push(format!(
                                "seq={seq} step={step}: fragment blocked while idle"
                            ));
                        }
                    }
                    false
                }
                11 => {
                    // Advance clock past 5s timeout occasionally: expiry
                    // releases only host_nav_in_flight and timer (keeping
                    // approval and host_loads for legitimate slow loads).
                    let secs = [1, 3, 5, 6][(next(&mut seed) as usize) % 4];
                    now += std::time::Duration::from_secs(secs);
                    let expired = wv.inner.lock().unwrap().nav.expire_if_stale(now);
                    if expired {
                        let r = wv.inner.lock().unwrap();
                        if r.nav.host_nav_in_flight || r.nav.host_nav_started_at.is_some() {
                            violations.push(format!(
                                "seq={seq} step={step}: expiry left fragment guard armed"
                            ));
                        }
                    }
                    false
                }
                12 => {
                    // Cross-pin subresource safety check.
                    if let (Some(so), Some(oo)) = (&site_origin, &other_origin) {
                        let cur = wv.committed_url();
                        if cur.starts_with(so) {
                            if wv
                                .simulate_preview_request(&format!("{oo}/page.html"), false, None)
                                .is_some()
                            {
                                violations.push(format!(
                                    "seq={seq} step={step}: cross-pin other read from site"
                                ));
                            }
                        } else if cur.starts_with(oo)
                            && wv
                                .simulate_preview_request(&format!("{so}/app.js"), false, None)
                                .is_some()
                        {
                            violations.push(format!(
                                "seq={seq} step={step}: cross-pin site read from other"
                            ));
                        }
                    }
                    false
                }
                _ => {
                    // Stale host URL / forged refusal via finish_host_file_load.
                    if let Some(ref so) = site_origin {
                        let _ = wv.finish_host_file_load_at(&format!("{so}/.env"), now);
                        last_pending = None;
                        true
                    } else {
                        false
                    }
                }
            };
            let r = wv.inner.lock().unwrap();
            if r.nav.host_loads.len() > 1 {
                violations.push(format!("seq={seq} step={step}: host_loads len > 1"));
            }
            if r.nav.approval.pending().is_some_and(|p| p.contains('#')) {
                violations.push(format!("seq={seq} step={step}: fragment in approval"));
            }
            if reset_expected {
                if r.nav.host_nav_in_flight {
                    violations.push(format!(
                        "seq={seq} step={step} op={op}: host_nav_in_flight stuck"
                    ));
                }
                if r.provisional_url.is_some() {
                    violations.push(format!(
                        "seq={seq} step={step} op={op}: provisional_url stuck"
                    ));
                }
                if r.nav.approval.pending().is_some() {
                    violations.push(format!("seq={seq} step={step} op={op}: approval stuck"));
                }
                if !r.nav.host_loads.is_empty() {
                    violations.push(format!("seq={seq} step={step} op={op}: host_loads stuck"));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "mock fuzz violations ({}): {:?}",
        violations.len(),
        &violations[..violations.len().min(10)]
    );
}

#[test]
fn mock_r10_redirect_blocked_and_keyed_approval() {
    let dir = site("r10-mock");
    std::fs::create_dir_all(dir.join("site")).unwrap();
    std::fs::create_dir_all(dir.join("other")).unwrap();
    std::fs::create_dir_all(dir.join("outside")).unwrap();
    std::fs::write(dir.join("site/index.html"), "<h1>site</h1>").unwrap();
    std::fs::write(dir.join("other/page.html"), "<h1>other</h1>").unwrap();
    std::fs::write(dir.join("outside/secret.html"), "<h1>secret</h1>").unwrap();
    let outside_url =
        url::Url::from_file_path(std::fs::canonicalize(dir.join("outside/secret.html")).unwrap())
            .unwrap()
            .to_string();

    let (mut wv, log, _) = recording(None);
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    let t0 = std::time::Instant::now();
    let pending = wv
        .begin_host_file_load_at(&dir.join("other/page.html"), "", t0)
        .unwrap();
    let host_ptr = wv.inner.lock().unwrap().last_host_nav_ptr;
    assert!(wv.simulate_did_start_provisional(host_ptr));

    // W4: wrong/null nav_ptr must not consume the host's confirmed approval.
    assert!(!wv.simulate_scheme_task_for_at(host_ptr + 0x100, &pending, t0));
    assert!(!wv.simulate_scheme_task_for_at(0, &pending, t0));
    // Host's own nav_ptr consumes it once.
    assert!(wv.simulate_scheme_task_for_at(host_ptr, &pending, t0));
    assert!(!wv.simulate_scheme_task_for_at(host_ptr, &pending, t0));

    // W1: server redirect to file:// while site/index.html is committed is blocked.
    let _pending2 = wv
        .begin_host_file_load_at(&dir.join("other/page.html"), "", t0)
        .unwrap();
    let host_ptr2 = wv.inner.lock().unwrap().last_host_nav_ptr;
    let dec = wv.simulate_server_redirect(host_ptr2, &outside_url);
    assert_eq!(dec, NavDecision::Block(policy::NavBlock::FileNotAllowed));
    assert!(log.borrow().iter().any(|e| matches!(
        e,
        BrowserEvent::NavigationBlocked {
            reason: policy::NavBlock::FileNotAllowed,
            ..
        }
    )));
}

/// B3 / B4: test hooks drive the shared production handlers
/// (`handle_scheme_task_approval`, `handle_server_redirect`,
/// `handle_blocked_nav_action`), so unkeyed approvals are rejected,
/// redirects bump `host_generation`, and a blocked main-frame action
/// never clears another navigation's pending redirect.
#[test]
fn r15_b3_b4_hooks_drive_production_handlers() {
    let dir = site("r15-b3-b4");
    let (mut wv, log, _) = recording(None);
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    let t0 = std::time::Instant::now();

    // Unkeyed approval (no _hcap) must be refused by both scheme-task hooks.
    let unkeyed_url = "hermes-preview://tok/index.html";
    {
        let mut r = wv.inner.lock().unwrap();
        r.nav.approval_bound_to_host_nav = true;
        r.nav.approval_nav_ptr = 0x200;
        r.nav.approval_provisional_confirmed = true;
        r.nav
            .approval
            .approve_for_against_with_cap(0x200, unkeyed_url, "", false, None);
    }
    assert!(
        !wv.simulate_scheme_task_at(unkeyed_url, t0),
        "simulate_scheme_task_at must reject unkeyed approval via take_approved_document_cap"
    );
    assert!(
        !wv.simulate_scheme_task_for_at(0x200, unkeyed_url, t0),
        "simulate_scheme_task_for_at must reject unkeyed approval via take_approved_document_cap"
    );
    // Keyed, provisionally confirmed host load: mismatched/empty mainDocumentURL
    // must fail closed through all scheme-task hooks without consuming the cap.
    std::fs::create_dir_all(dir.join("other")).unwrap();
    std::fs::write(dir.join("other/page.html"), "<h1>other</h1>").unwrap();
    let cap_url = wv
        .begin_host_file_load_with_action_at(&dir.join("other/page.html"), "", t0, t0)
        .unwrap();
    let cap_ptr = wv.inner.lock().unwrap().last_host_nav_ptr;
    assert!(wv.simulate_did_start_provisional(cap_ptr));
    assert!(
        !wv.simulate_scheme_task_with_main_doc_at("", &cap_url, t0),
        "empty mainDocumentURL must fail closed via simulate_scheme_task_with_main_doc_at"
    );
    assert!(
        !wv.simulate_scheme_task_with_main_doc_at("hermes-preview://other/x.html", &cap_url, t0),
        "mismatched mainDocumentURL must fail closed via simulate_scheme_task_with_main_doc_at"
    );
    assert!(
        !wv.simulate_scheme_task_for_with_main_doc_at(cap_ptr, "", &cap_url, t0),
        "empty mainDocumentURL must fail closed via simulate_scheme_task_for_with_main_doc_at"
    );
    assert!(
        !wv.simulate_scheme_task_for_with_main_doc_at(
            cap_ptr,
            "hermes-preview://other/x.html",
            &cap_url,
            t0
        ),
        "mismatched mainDocumentURL must fail closed via simulate_scheme_task_for_with_main_doc_at"
    );
    assert_eq!(
        wv.finish_host_file_load_with_main_doc_at("hermes-preview://other/x.html", &cap_url, t0),
        Err(LoadRefused::FileNotAllowed),
        "mismatched mainDocumentURL must fail closed via finish_host_file_load_with_main_doc_at"
    );
    // Re-mint after finish_host_file_load refusal resets provisional nav state.
    let cap_url2 = wv
        .begin_host_file_load_with_action_at(&dir.join("other/page.html"), "", t0, t0)
        .unwrap();
    let cap_ptr2 = wv.inner.lock().unwrap().last_host_nav_ptr;
    assert!(wv.simulate_did_start_provisional(cap_ptr2));
    assert!(
        !wv.simulate_scheme_task_with_main_doc_at("hermes-preview://other/x.html", &cap_url2, t0),
        "mismatched mainDocumentURL must fail closed without consuming the cap"
    );
    assert!(
        wv.simulate_scheme_task_with_main_doc_at(&cap_url2, &cap_url2, t0),
        "matching mainDocumentURL must consume the cap once"
    );
    assert!(
        !wv.simulate_scheme_task_with_main_doc_at(&cap_url2, &cap_url2, t0),
        "second task for same cap must fail closed"
    );
    {
        let mut r = wv.inner.lock().unwrap();
        r.nav.reset();
        r.nav.committed_url = unkeyed_url.into();
    }

    // Server redirect hook bumps host_generation and uses the nav's real
    // source URL; a subsequent blocked main-frame action preserves it.
    let gen_before = wv.inner.lock().unwrap().host_generation;
    let dec = wv.simulate_server_redirect(0x300, "file:///etc/passwd");
    assert_eq!(dec, NavDecision::Block(policy::NavBlock::FileNotAllowed));
    let (gen_after, has_300) = {
        let r = wv.inner.lock().unwrap();
        (
            r.host_generation,
            r.nav.has_pending_server_redirect_for(0x300),
        )
    };
    assert_eq!(
        gen_after,
        gen_before.wrapping_add(1),
        "simulate_server_redirect must bump host_generation"
    );
    assert!(
        has_300,
        "blocked main-frame redirect must keep 0x300 pending until did_fail/did_finish/did_commit"
    );
    assert!(log.borrow().iter().any(|e| matches!(
        e,
        BrowserEvent::NavigationBlocked {
            kind: policy::NavBlockKind::UnsafeRedirect,
            ..
        }
    )));

    // An unrelated blocked main-frame navigation must not clear 0x300's entry.
    let dec2 = wv.simulate_page_navigation("file:///etc/hosts", true, false);
    assert_eq!(dec2, NavDecision::Block(policy::NavBlock::FileNotAllowed));
    assert!(
        wv.inner
            .lock()
            .unwrap()
            .nav
            .has_pending_server_redirect_for(0x300)
    );
    // begin_host_file_load_with_action_at must propagate is_redir into nav_block_kind.
    log.borrow_mut().clear();
    assert_eq!(
        wv.begin_host_file_load_with_action_at(&dir.join("other/page.html"), "", t0, t0),
        Err(LoadRefused::FileNotAllowed)
    );
    assert!(
        log.borrow().iter().any(|e| matches!(
            e,
            BrowserEvent::NavigationBlocked {
                kind: policy::NavBlockKind::UnsafeRedirect,
                ..
            }
        )),
        "begin_host_file_load_with_action_at must forward is_redir to nav_block_kind"
    );
    // Ending 0x300 clears only 0x300.
    wv.inner.lock().unwrap().nav.did_fail(0x300);
    assert!(
        !wv.inner
            .lock()
            .unwrap()
            .nav
            .has_pending_server_redirect_for(0x300)
    );
}
