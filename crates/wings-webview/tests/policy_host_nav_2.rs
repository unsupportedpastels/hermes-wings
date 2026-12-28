//! Slow host loads, provisional binding, and host-nav independent fuzz.

use wings_webview::policy::*;

/// Round 8 (decision 1): legitimate slow host loads whose WebKit callbacks
/// arrive at 5, 6, 10, or 30 s still load and commit normally. Expiry releases
/// only `host_nav_in_flight` (the fragment-suppression guard) so other
/// navigations never wedge; it never clears `host_loads` or `approval`.
#[test]
fn slow_host_loads_commit_after_5s_6s_10s_30s() {
    let a = "hermes-preview://ta/sa/site/index.html";
    let b = "hermes-preview://tb/sb/other/page.html";
    let t0 = std::time::Instant::now();
    for delay_secs in [5u64, 6, 10, 30] {
        let d = std::time::Duration::from_secs(delay_secs);
        // (a) Late decidePolicy on initial load (nothing committed yet).
        let mut t = HostNavTracker::default();
        t.begin_host_load(b.to_string(), t0);
        t.finish_load_request(0x100);
        let consumed = t.take_host_load(b, t0 + d);
        assert!(
            consumed,
            "initial slow decidePolicy at {delay_secs}s must match host_loads"
        );
        assert!(t.decide_allow(b, Some(true), true, consumed, false, t0 + d));
        assert!(t.did_start_provisional(0x100));
        assert!(
            t.take_approved_document(b, t0 + d),
            "initial slow scheme task at {delay_secs}s must succeed"
        );
        t.did_commit(b.to_string());
        assert_eq!(t.committed_url, b);

        // (b) Late decidePolicy on re-pin load (A already committed).
        let mut t = HostNavTracker::default();
        t.did_commit(a.to_string());
        t.begin_host_load(b.to_string(), t0);
        t.finish_load_request(0x200);
        let consumed = t.take_host_load(b, t0 + d);
        assert!(
            consumed,
            "re-pin slow decidePolicy at {delay_secs}s must match host_loads"
        );
        assert!(t.decide_allow(b, Some(true), true, consumed, false, t0 + d));
        assert!(t.did_start_provisional(0x200));
        assert!(t.take_approved_document(b, t0 + d + std::time::Duration::from_secs(30)));
        t.did_commit(b.to_string());
        assert_eq!(t.committed_url, b);

        // (c) Prompt decidePolicy at 0 s and 4 s, slow startURLSchemeTask at 5/6/10/30 s.
        for allow_at in [0u64, 4] {
            let ta = t0 + std::time::Duration::from_secs(allow_at);
            let mut t = HostNavTracker::default();
            t.did_commit(a.to_string());
            t.begin_host_load(b.to_string(), t0);
            t.finish_load_request(0x300);
            let consumed = t.take_host_load(b, ta);
            assert!(consumed);
            assert!(t.decide_allow(b, Some(true), true, consumed, false, ta));
            assert!(t.did_start_provisional(0x300));
            assert!(
                t.take_approved_document(b, t0 + d),
                "decidePolicy at {allow_at}s + scheme task at {delay_secs}s must approve document"
            );
            t.did_commit(b.to_string());
            assert_eq!(t.committed_url, b);
        }

        // (d) Abuse around expiry: a URL that does NOT match the latest host
        // record is still refused both before and after expiry.
        let mut t = HostNavTracker::default();
        t.did_commit(a.to_string());
        t.begin_host_load(b.to_string(), t0);
        t.finish_load_request(0x400);
        assert!(
            !t.is_host_load_in_flight(t0 + d),
            "silent drop at {delay_secs}s releases fragment guard"
        );
        assert!(
            !t.take_host_load(a, t0 + d),
            "non-matching URL refused after expiry at {delay_secs}s"
        );
        assert!(!t.take_host_load("hermes-preview://tb/WRONG/other/page.html", t0 + d));
        assert!(!t.take_host_load("hermes-preview://tb/sb/other/page.html?x=1", t0 + d));
        assert!(t.decide_allow(
            &format!("{a}#after-expiry"),
            Some(true),
            false,
            false,
            false,
            t0 + d
        ));
    }
}

/// Round 8 (decision 1): `did_start_provisional` binds non-committed preview
/// approvals to the host's `WKNavigation*` (closing the "active host record"
/// caveat for previously-visited pins) and disarms the silent-drop timer once
/// WebKit calls back.
#[test]
fn did_start_provisional_binds_host_identity_and_disarms_timer() {
    let a = "hermes-preview://ta/sa/site/index.html";
    let a2 = "hermes-preview://ta/sa/site/page2.html";
    let b = "hermes-preview://tb/sb/other/page.html";
    let t0 = std::time::Instant::now();

    // (a) Matching WKNavigation* disarms timer; scheme task at 30 s succeeds.
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(b.to_string(), t0);
    t.finish_load_request(0x100);
    let consumed = t.take_host_load(b, t0);
    assert!(consumed);
    assert!(t.decide_allow(b, Some(true), true, consumed, false, t0));
    assert!(t.approval_bound_to_host_nav);
    assert_eq!(t.approval_nav_ptr, 0x100);
    assert!(t.did_start_provisional(0x100));
    assert!(
        t.host_nav_started_at.is_none(),
        "matching provisional start disarms silent-drop timer"
    );
    assert!(!t.expire_if_stale(t0 + std::time::Duration::from_secs(30)));
    assert!(t.take_approved_document(b, t0 + std::time::Duration::from_secs(30)));

    // (b) Forged page navigation to previously-visited non-committed pin B:
    // mismatched WKNavigation* in did_start_provisional revokes approval.
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(b.to_string(), t0);
    t.finish_load_request(0x200);
    let consumed = t.take_host_load(b, t0);
    assert!(consumed);
    assert!(t.decide_allow(b, Some(true), true, consumed, false, t0));
    assert!(
        !t.did_start_provisional(0xBAD),
        "forged navigation ptr must not match"
    );
    assert_eq!(
        t.approval.pending(),
        None,
        "hijacked non-committed approval must be revoked"
    );
    assert!(
        !t.take_approved_document(b, t0),
        "scheme task must see main_frame=false"
    );

    // (c) Synchronous decide_action before finish_load_request still binds ptr.
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(b.to_string(), t0);
    let consumed = t.take_host_load(b, t0);
    assert!(t.decide_allow(b, Some(true), true, consumed, false, t0));
    assert_eq!(t.approval_nav_ptr, 0);
    t.finish_load_request(0x300);
    assert_eq!(t.approval_nav_ptr, 0x300);
    assert!(!t.did_start_provisional(0xBAD));
    assert_eq!(t.approval.pending(), None);

    // (d) Same-origin committed preview host load is ALSO bound to host_nav_ptr
    // — no approval_nav_ptr = 0 wildcard (B3).
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(a2.to_string(), t0);
    t.finish_load_request(0x400);
    let consumed = t.take_host_load(a2, t0);
    assert!(t.decide_allow(a2, Some(true), true, consumed, false, t0));
    assert!(t.approval_bound_to_host_nav);
    assert_eq!(t.approval_nav_ptr, 0x400);
    assert!(
        !t.take_approved_document_for(0, a2, t0),
        "no null-ptr wildcard for same-origin host loads"
    );
    assert!(!t.take_approved_document_for(0x999, a2, t0));
    assert!(
        !t.take_approved_document_for(0x400, a2, t0),
        "must fail before did_start_provisional"
    );
    assert!(t.did_start_provisional(0x400));
    assert!(t.take_approved_document_for(0x400, a2, t0));
    assert!(!t.take_approved_document_for(0x400, a2, t0), "single use");
}

/// Round 8 (decision 1): independent 10,000 × 60 = 600,000-step fuzz over
/// `HostNavTracker` covering slow callbacks (0/4/5/6/10/30 s), forged
/// `WKNavigation*` provisional starts, expiry, reloads, and resets.
#[test]
fn host_nav_independent_fuzz_600000_steps_zero_violations() {
    let urls = [
        "hermes-preview://ta/sa/site/index.html",
        "hermes-preview://ta/sa/site/page2.html",
        "hermes-preview://tb/sb/other/page.html",
        "hermes-preview://tb/sb/other/page.html?id=3#part",
        "hermes-preview://tc/sc/third/doc.html#top",
    ];
    let external = [
        "https://example.com/",
        "about:blank",
        "data:text/html,x",
        "blob:https://example.com/1",
    ];
    let mut seed: u64 = 0x5E_ED_B1_08_20_26_12_17;
    let next = |s: &mut u64| -> u64 {
        let mut x = *s;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *s = x;
        x
    };
    let mut stale_consumptions = 0usize;
    let mut stuck_in_flight = 0usize;
    let mut double_uses = 0usize;
    let mut bad_reload_approvals = 0usize;
    let mut bad_target_approvals = 0usize;
    let mut hijacked_non_committed = 0usize;

    for _seq in 0..10_000usize {
        let mut t = HostNavTracker::default();
        let mut now = std::time::Instant::now();
        let mut next_nav: usize = 0x100;
        let mut active_host_url: Option<String> = None;
        let mut pending_host_ptr: usize = 0;
        let mut last_approved: Option<String> = None;

        for step in 0..60usize {
            let op = next(&mut seed) % 19;
            match op {
                0 => {
                    let u = urls[(next(&mut seed) as usize) % urls.len()].to_string();
                    t.begin_host_load(u.clone(), now);
                    let nav = if next(&mut seed) % 6 == 0 {
                        0
                    } else {
                        let p = next_nav;
                        next_nav += 0x10;
                        p
                    };
                    t.finish_load_request(nav);
                    if nav == 0 {
                        active_host_url = None;
                        pending_host_ptr = 0;
                        last_approved = None;
                        if t.host_nav_in_flight || !t.host_loads.is_empty() {
                            stuck_in_flight += 1;
                        }
                    } else {
                        active_host_url = Some(u);
                        pending_host_ptr = nav;
                        last_approved = None;
                    }
                }
                1 => {
                    if let Some(u) = active_host_url.clone() {
                        let action_url = if next(&mut seed) % 2 == 0 {
                            without_fragment(&u)
                        } else {
                            &u
                        };
                        let consumed = t.take_host_load(action_url, now);
                        let _ =
                            t.decide_allow(action_url, Some(true), consumed, consumed, false, now);
                        if consumed {
                            last_approved = t.approval.pending().map(str::to_string);
                        }
                    }
                }
                2 => {
                    // Non-matching page URL must never consume host_loads.
                    let u = urls[(next(&mut seed) as usize) % urls.len()];
                    let matches_active = active_host_url
                        .as_deref()
                        .is_some_and(|a| same_url_without_fragment(a, u));
                    let consumed = t.take_host_load(u, now);
                    if consumed && !matches_active {
                        stale_consumptions += 1;
                    }
                    let _ = t.decide_allow(u, Some(true), consumed, consumed, false, now);
                    last_approved = t.approval.pending().map(str::to_string);
                }
                3 => {
                    // did_start_provisional with matching or forged nav_ptr.
                    let forged = next(&mut seed) % 2 == 0;
                    let ptr = if forged {
                        0xBAD0 + step
                    } else {
                        pending_host_ptr
                    };
                    let bound = t.approval_bound_to_host_nav;
                    let expected_ptr = t.approval_nav_ptr;
                    let matched = t.did_start_provisional(ptr);
                    if matched {
                        active_host_url = None;
                    }
                    if forged
                        && bound
                        && expected_ptr != 0
                        && ptr != expected_ptr
                        && t.approval.pending().is_some()
                    {
                        hijacked_non_committed += 1;
                    }
                    if !forged
                        && pending_host_ptr != 0
                        && t.host_nav_ptr == pending_host_ptr
                        && t.host_nav_started_at.is_some()
                    {
                        stuck_in_flight += 1;
                    }
                }
                4 => {
                    let u = external[(next(&mut seed) as usize) % external.len()];
                    let _ = t.decide_allow(u, Some(true), false, false, false, now);
                    active_host_url = None;
                    pending_host_ptr = 0;
                    last_approved = None;
                    if t.host_nav_in_flight || !t.host_loads.is_empty() {
                        stuck_in_flight += 1;
                    }
                }
                5 => {
                    let target = if next(&mut seed) % 2 == 0 {
                        None
                    } else {
                        Some(false)
                    };
                    let u = urls[(next(&mut seed) as usize) % urls.len()];
                    let before = t.approval.pending().map(str::to_string);
                    let _ = t.decide_allow(u, target, false, false, false, now);
                    if before != t.approval.pending().map(str::to_string) {
                        bad_target_approvals += 1;
                    }
                }
                6 => {
                    let u = urls[(next(&mut seed) as usize) % urls.len()];
                    let before = t.approval.pending().map(str::to_string);
                    let committed = t.committed_url.clone();
                    let _ = t.decide_allow(u, Some(true), true, false, true, now);
                    let after = t.approval.pending().map(str::to_string);
                    let mismatch =
                        committed.is_empty() || !same_url_without_fragment(&committed, u);
                    if mismatch && after.is_some() && after != before {
                        bad_reload_approvals += 1;
                    }
                }
                7 => {
                    let u = last_approved.take().unwrap_or_else(|| {
                        urls[(next(&mut seed) as usize) % urls.len()].to_string()
                    });
                    if t.take_approved_document(&u, now) && t.take_approved_document(&u, now) {
                        double_uses += 1;
                    }
                }
                8..=11 => {
                    let u = urls[(next(&mut seed) as usize) % urls.len()];
                    if op == 8 {
                        t.did_commit(u.to_string());
                    } else if op == 9 {
                        t.did_fail(pending_host_ptr);
                    } else if op == 10 {
                        t.web_content_terminated();
                    } else {
                        t.reset();
                    }
                    active_host_url = None;
                    pending_host_ptr = 0;
                    last_approved = None;
                    if t.host_nav_in_flight
                        || !t.host_loads.is_empty()
                        || t.approval.pending().is_some()
                    {
                        stuck_in_flight += 1;
                    }
                }
                12 => {
                    let ptr = [0, t.host_nav_ptr, 0xDEAD][(next(&mut seed) as usize) % 3];
                    let clears = ptr == 0 || t.host_nav_ptr == 0 || ptr == t.host_nav_ptr;
                    t.did_finish(ptr, now);
                    if clears {
                        active_host_url = None;
                        pending_host_ptr = 0;
                        last_approved = None;
                        if t.host_nav_in_flight
                            || !t.host_loads.is_empty()
                            || t.approval.pending().is_some()
                        {
                            stuck_in_flight += 1;
                        }
                    }
                }
                _ => {
                    let secs = [0, 4, 5, 6, 10, 30][(next(&mut seed) as usize) % 6];
                    now += std::time::Duration::from_secs(secs);
                    if t.expire_if_stale(now)
                        && (t.host_nav_in_flight || t.host_nav_started_at.is_some())
                    {
                        stuck_in_flight += 1;
                    }
                }
            }
        }
    }
    assert_eq!(
        (
            stale_consumptions,
            stuck_in_flight,
            double_uses,
            bad_reload_approvals,
            bad_target_approvals,
            hijacked_non_committed
        ),
        (0, 0, 0, 0, 0, 0),
        "600,000-step independent fuzz violations"
    );
}
