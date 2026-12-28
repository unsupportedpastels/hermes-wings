use super::tests::{recording, site};
use super::*;

/// Round 7 (decisions 3 & 4): after `begin_host_file_load`, every reset /
/// cancel / error / crash / timeout path clears `host_nav_in_flight`,
/// `provisional_url`, `approval`, and `host_loads` so a subsequent
/// fragment navigation commits normally. Kills M4a (stop) and M4c (fail).
#[test]
fn mock_reset_paths_clear_in_flight_approval_and_host_loads() {
    let dir = site("r7-resets");
    let t0 = std::time::Instant::now();
    let assert_clean = |wv: &RecordingWebView, label: &str| {
        let r = wv.inner.lock().unwrap();
        assert!(
            !r.nav.host_nav_in_flight,
            "{label}: host_nav_in_flight stuck"
        );
        assert!(
            r.provisional_url.is_none(),
            "{label}: provisional_url stuck"
        );
        assert!(
            r.nav.approval.pending().is_none(),
            "{label}: approval stuck"
        );
        assert!(r.nav.host_loads.is_empty(), "{label}: host_loads stuck");
        assert!(r.nav.host_nav_started_at.is_none(), "{label}: timer stuck");
    };
    let assert_frag_commits = |wv: &RecordingWebView, label: &str| {
        let base = wv.committed_url();
        let base = base.split('#').next().unwrap();
        let target = format!("{base}#after-{label}");
        assert_eq!(
            wv.simulate_page_navigation(&target, true, false),
            NavDecision::Allow,
            "{label}"
        );
        assert_eq!(
            wv.committed_url(),
            target,
            "{label}: fragment nav must commit after reset"
        );
    };

    // (a) stop() — kills M4a.
    let (mut wv, _, _) = recording(None);
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    let _ = wv
        .begin_host_file_load(&dir.join("other/page.html"), "")
        .unwrap();
    wv.stop();
    assert_clean(&wv, "stop");
    assert_frag_commits(&wv, "stop");

    // (b) reload()
    let _ = wv
        .begin_host_file_load(&dir.join("other/page.html"), "")
        .unwrap();
    wv.reload();
    assert_clean(&wv, "reload");
    assert_frag_commits(&wv, "reload");

    // (c) finish_host_file_load() refusal — kills M4c.
    let _ = wv
        .begin_host_file_load(&dir.join("other/page.html"), "")
        .unwrap();
    // Forge a refused URL (wrong path/missing file) so open_preview_response returns None.
    let bad = wv
        .inner
        .lock()
        .unwrap()
        .nav
        .approval
        .pending()
        .unwrap()
        .replace("page.html", ".env");
    assert_eq!(
        wv.finish_host_file_load(&bad),
        Err(LoadRefused::FileNotAllowed)
    );
    assert_clean(&wv, "finish_refused");
    assert_frag_commits(&wv, "finish_refused");

    // (d) load_url()
    let _ = wv
        .begin_host_file_load(&dir.join("other/page.html"), "")
        .unwrap();
    wv.load_url("https://example.com/").unwrap();
    assert_clean(&wv, "load_url");
    assert_frag_commits(&wv, "load_url");

    // (e) load_html()
    let _ = wv
        .begin_host_file_load(&dir.join("other/page.html"), "")
        .unwrap();
    wv.load_html("<h1>hi</h1>");
    assert_clean(&wv, "load_html");
    assert_frag_commits(&wv, "load_html");

    // (f) go_back() with history >= 2
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    let _ = wv
        .begin_host_file_load(&dir.join("other/page.html"), "")
        .unwrap();
    wv.go_back();
    assert_clean(&wv, "go_back");
    assert_frag_commits(&wv, "go_back");

    // (f2) go_back() at index 0 (no commit follows; kills M18a/M18b).
    let (mut wv_b, _, _) = recording(None);
    wv_b.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    assert!(!wv_b.nav_state().can_go_back);
    let _ = wv_b
        .begin_host_file_load(&dir.join("other/page.html"), "")
        .unwrap();
    wv_b.go_back();
    assert_clean(&wv_b, "go_back_idx0");
    assert_frag_commits(&wv_b, "go_back_idx0");

    // (f3) direct step(-1) at index 0 (no commit follows; kills M18b).
    let _ = wv_b
        .begin_host_file_load(&dir.join("other/page.html"), "")
        .unwrap();
    wv_b.step(-1);
    assert_clean(&wv_b, "step_idx0");
    assert_frag_commits(&wv_b, "step_idx0");

    // (g) go_forward() at last history entry (no commit follows).
    assert!(!wv.nav_state().can_go_forward);
    let _ = wv
        .begin_host_file_load(&dir.join("other/page.html"), "")
        .unwrap();
    wv.go_forward();
    assert_clean(&wv, "go_forward");
    assert_frag_commits(&wv, "go_forward");

    // (h) web_content_terminated(): clears host-load state and fails CLOSED
    // (denying local file / preview actions) until a new verified host load commits (B1 / A14).
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    let _ = wv
        .begin_host_file_load(&dir.join("other/page.html"), "")
        .unwrap();
    let local_cur = wv.committed_url();
    let raw_file = url::Url::from_file_path(dir.join("site/index.html"))
        .unwrap()
        .to_string();
    wv.simulate_web_content_terminated();
    assert_clean(&wv, "web_content_terminated");
    assert!(wv.inner.lock().unwrap().nav.terminated_locked);
    assert_eq!(wv.file_pin(), None);
    assert_eq!(
        wv.simulate_page_navigation(
            &format!("{}#after-wct", local_cur.split('#').next().unwrap()),
            true,
            false
        ),
        NavDecision::Block(policy::NavBlock::FileNotAllowed),
        "web_content_terminated must lock out local preview actions until a verified host load commits"
    );
    assert_eq!(
        wv.simulate_page_navigation(&raw_file, true, false),
        NavDecision::Block(policy::NavBlock::FileNotAllowed),
        "web_content_terminated must lock out raw file actions until a verified host load commits"
    );
    // Recovery: a fresh verified host load commits and unlocks the view.
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    assert!(!wv.inner.lock().unwrap().nav.terminated_locked);
    assert_frag_commits(&wv, "web_content_terminated_recovered");

    // (i) 5 s silent-drop timeout guard releases host_nav_in_flight and
    // timer so fragment navs commit, while preserving approval for a
    // legitimate slow scheme task.
    let pending_url = wv
        .begin_host_file_load_at(&dir.join("other/page.html"), "", t0)
        .unwrap();
    let cur = wv.committed_url();
    let cur_base = cur.split('#').next().unwrap();
    let blocked_frag = format!("{cur_base}#at-4s");
    wv.simulate_page_navigation_at(
        &blocked_frag,
        true,
        false,
        t0 + std::time::Duration::from_secs(4),
    );
    assert_eq!(
        wv.committed_url(),
        cur,
        "fragment nav suppressed while host load active (<5s)"
    );
    let after_timeout = format!("{cur_base}#at-5s");
    wv.simulate_page_navigation_at(&after_timeout, true, false, t0 + policy::HOST_NAV_TIMEOUT);
    {
        let r = wv.inner.lock().unwrap();
        assert!(
            !r.nav.host_nav_in_flight,
            "timeout_5s: host_nav_in_flight must clear"
        );
        assert!(
            r.nav.host_nav_started_at.is_none(),
            "timeout_5s: timer must clear"
        );
        assert!(
            r.nav.approval.pending().is_some(),
            "timeout_5s: approval survives for late scheme task"
        );
    }
    assert_eq!(
        wv.committed_url(),
        after_timeout,
        "fragment nav commits after 5s silent-drop timeout"
    );
    assert_eq!(
        wv.finish_host_file_load_at(&pending_url, t0 + std::time::Duration::from_secs(10)),
        Ok(())
    );
    assert_clean(&wv, "timeout_5s_committed");

    // (j) superseding page https:// navigation while host load in flight.
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    let _ = wv
        .begin_host_file_load(&dir.join("other/page.html"), "")
        .unwrap();
    assert_eq!(
        wv.simulate_page_navigation("https://supersede.example/", true, false),
        NavDecision::Allow
    );
    assert_clean(&wv, "supersede_https");
    assert_frag_commits(&wv, "supersede_https");
}

/// Round 8 (decision 1): slow host loads on `RecordingWebView` commit at
/// 5, 6, 10, and 30 s for both initial and re-pin loads, covering late
/// `decidePolicy`, late `startURLSchemeTask`, matching `did_start_provisional`
/// disarming the timer, and mismatched `did_start_provisional` revoking a
/// non-committed pin approval.
#[test]
fn mock_slow_host_loads_commit_after_5s_6s_10s_30s() {
    let dir = site("r8-slow");
    let t0 = std::time::Instant::now();
    for delay_secs in [5u64, 6, 10, 30] {
        let d = std::time::Duration::from_secs(delay_secs);
        // (a) Initial load with slow startURLSchemeTask.
        let (wv, _, _) = recording(None);
        let url = wv
            .begin_host_file_load_at(&dir.join("site/index.html"), "", t0)
            .unwrap();
        assert_eq!(
            wv.finish_host_file_load_at(&url, t0 + d),
            Ok(()),
            "initial slow host load at {delay_secs}s must commit"
        );
        assert!(wv.committed_url().ends_with("/site/index.html"));

        // (b) Re-pin load with slow startURLSchemeTask.
        let (mut wv, _, _) = recording(None);
        wv.load_file(dir.join("site/index.html").to_str().unwrap())
            .unwrap();
        let url = wv
            .begin_host_file_load_at(&dir.join("other/page.html"), "", t0)
            .unwrap();
        assert_eq!(
            wv.finish_host_file_load_at(&url, t0 + d),
            Ok(()),
            "re-pin slow host load at {delay_secs}s must commit"
        );
        assert!(wv.committed_url().ends_with("/other/page.html"));

        // (c) Late decidePolicy at 5/6/10/30 s + scheme task after that.
        let (mut wv, _, _) = recording(None);
        wv.load_file(dir.join("site/index.html").to_str().unwrap())
            .unwrap();
        let url = wv
            .begin_host_file_load_with_action_at(&dir.join("other/page.html"), "", t0, t0 + d)
            .unwrap();
        let nav_ptr = wv.inner.lock().unwrap().nav.host_nav_ptr;
        assert!(wv.simulate_did_start_provisional(nav_ptr));
        assert!(wv.inner.lock().unwrap().nav.host_nav_started_at.is_none());
        assert_eq!(
            wv.finish_host_file_load_at(&url, t0 + d + std::time::Duration::from_secs(30)),
            Ok(())
        );
        assert!(wv.committed_url().ends_with("/other/page.html"));
    }

    // (d) Forged navigation with mismatched WKNavigation* is refused.
    let (mut wv, _, _) = recording(None);
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    let url = wv
        .begin_host_file_load_at(&dir.join("other/page.html"), "", t0)
        .unwrap();
    // Round 9: scheme task before did_start_provisional fails closed.
    assert!(
        !wv.simulate_scheme_task_at(&url, t0),
        "scheme task before provisional must fail closed"
    );
    assert!(!wv.simulate_did_start_provisional(0xBAD));
    assert_eq!(
        wv.finish_host_file_load_at(&url, t0),
        Err(LoadRefused::FileNotAllowed)
    );
    assert!(wv.committed_url().ends_with("/site/index.html"));
}

/// Round 9 (decision 7): after a post-provisional silent drop, a new
/// preview load supersedes the old one (old approval unusable, new load
/// commits), and `nav_state().loading` / `progress` follow WebKit's own
/// progress rather than `host_nav_in_flight`.
#[test]
fn mock_post_provisional_silent_drop_supersede_and_spinner_state() {
    let dir = site("r9-supersede");
    let t0 = std::time::Instant::now();
    let (mut wv, _, _) = recording(None);
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    let old_url = wv
        .begin_host_file_load_at(&dir.join("other/page.html"), "", t0)
        .unwrap();
    let old_ptr = wv.inner.lock().unwrap().nav.host_nav_ptr;
    assert!(wv.simulate_did_start_provisional(old_ptr));
    // WebKit reports loading=false even while host_nav_in_flight stays true.
    wv.simulate_progress("site", false, 1.0);
    assert!(wv.inner.lock().unwrap().nav.host_nav_in_flight);
    assert!(
        !wv.nav_state().loading,
        "spinner follows WebKit isLoading, not host_nav_in_flight"
    );
    // No timer clears a post-provisional load.
    assert!(
        !wv.inner
            .lock()
            .unwrap()
            .nav
            .expire_if_stale(t0 + std::time::Duration::from_secs(60))
    );
    // New preview load supersedes it.
    let new_url = wv
        .begin_host_file_load_at(
            &dir.join("site/sub/page.html"),
            "",
            t0 + std::time::Duration::from_secs(61),
        )
        .unwrap();
    assert!(
        !wv.simulate_scheme_task_at(&old_url, t0 + std::time::Duration::from_secs(61)),
        "old approval unusable after supersede"
    );
    assert_eq!(
        wv.finish_host_file_load_at(&new_url, t0 + std::time::Duration::from_secs(61)),
        Ok(())
    );
    assert!(
        !wv.simulate_did_start_provisional(old_ptr),
        "old nav ptr unusable after supersede"
    );
    assert!(wv.committed_url().ends_with("/site/sub/page.html"));
    assert!(!wv.inner.lock().unwrap().nav.host_nav_in_flight);
}

#[test]
fn simulate_progress_sanitizes_non_finite_and_out_of_range_values() {
    let (wv, _, _) = recording(None);
    for (input, expected) in [
        (f64::NAN, 0.0),
        (f64::INFINITY, 0.0),
        (f64::NEG_INFINITY, 0.0),
        (-0.25, 0.0),
        (0.0, 0.0),
        (0.5, 0.5),
        (1.0, 1.0),
        (1.75, 1.0),
    ] {
        wv.simulate_progress("p", true, input);
        let st = wv.nav_state();
        assert_eq!(st.progress, expected, "input={input}");
        assert!(st.progress.is_finite());
        assert_eq!(st, wv.nav_state());
    }
}

#[test]
fn fragment_navigation_strips_capability_token_from_history_and_committed_url() {
    let dir = site("r42-frag-hcap");
    let (mut wv, _, _) = recording(None);
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    let base = wv.committed_url();
    let frag_with_cap = format!("{base}?_hcap=deadbeef&k=1#sec");
    let frag_clean = format!("{base}?k=1#sec");
    // Align committed URL with `?k=1` so the navigation is same-document.
    assert_eq!(
        wv.simulate_page_navigation(&format!("{base}?k=1"), true, false),
        NavDecision::Allow
    );
    assert_eq!(
        wv.simulate_page_navigation(&frag_with_cap, true, false),
        NavDecision::Allow
    );
    assert_eq!(wv.committed_url(), frag_clean);
    assert!(!wv.committed_url().contains("_hcap"));
    assert_eq!(wv.inner.lock().unwrap().nav.committed_url, frag_clean);
    wv.go_back();
    wv.go_forward();
    assert_eq!(wv.committed_url(), frag_clean);
}

#[test]
fn recording_buffers_are_bounded_and_retain_newest_entries() {
    let (mut wv, _, _) = recording(None);
    let total_calls = MAX_RECORDED_CALLS + 17;
    for i in 0..total_calls {
        wv.set_inspectable(i % 2 == 1);
    }
    let calls = wv.calls();
    assert_eq!(calls.len(), MAX_RECORDED_CALLS);
    assert_eq!(
        calls.last().map(String::as_str),
        Some("set_inspectable false")
    );
    assert_eq!(
        calls.first().map(String::as_str),
        Some("set_inspectable true")
    );

    let (mut wv_hist, _, _) = recording(None);
    let total_hist = MAX_RECORDED_HISTORY + 9;
    for i in 0..total_hist {
        wv_hist
            .load_url(&format!("https://example.com/p/{i}"))
            .unwrap();
    }
    assert_eq!(
        wv_hist.inner.lock().unwrap().history.len(),
        MAX_RECORDED_HISTORY
    );
    assert_eq!(
        wv_hist.nav_state().url,
        format!("https://example.com/p/{}", total_hist - 1)
    );
    assert!(wv_hist.nav_state().can_go_back);
    assert!(!wv_hist.nav_state().can_go_forward);
    for _ in 0..total_hist + 5 {
        wv_hist.go_back();
    }
    assert_eq!(wv_hist.nav_state().url, "https://example.com/p/9");
    assert!(!wv_hist.nav_state().can_go_back);

    let (mut wv_res, _, _) = recording(None);
    let total_res = MAX_SCRIPT_RESULTS + 5;
    for i in 0..total_res {
        wv_res.push_script_result(Ok(format!("r{i}")));
    }
    assert_eq!(
        wv_res.inner.lock().unwrap().script_results.len(),
        MAX_SCRIPT_RESULTS
    );
    let got = std::rc::Rc::new(std::cell::RefCell::new(None));
    let slot = got.clone();
    wv_res.evaluate_script("1", Box::new(move |r| *slot.borrow_mut() = Some(r)));
    assert_eq!(*got.borrow(), Some(Ok("r5".to_string())));
}
