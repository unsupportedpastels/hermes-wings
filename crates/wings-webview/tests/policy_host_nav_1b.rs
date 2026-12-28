//! Host-nav liveness matrix and model fuzz (3000 sequences).

use wings_webview::policy::*;

/// Round 7 (decision 1): 3,000-sequence MacModel fuzz directly over
/// `HostNavTracker` verifying 0 violations across all classes (stale
/// `host_loads`, stuck `host_nav_in_flight`, approval leaks, reload spoofing,
/// fragment smuggling, single-use consumption, and post-reset fragment liveness).
#[test]
fn mac_model_fuzz_3000_sequences_zero_violations() {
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
    let mut seed: u64 = 0xCA_FE_BA_BE_20_26_12_17;
    let next = |s: &mut u64| -> u64 {
        let mut x = *s;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *s = x;
        x
    };
    let mut stale_consumptions = 0usize;
    let mut stuck_host_loads = 0usize;
    let mut stuck_in_flight = 0usize;
    let mut bad_reload_approvals = 0usize;
    let mut bad_target_approvals = 0usize;
    let mut double_uses = 0usize;
    let mut fragment_in_approval = 0usize;
    let mut blocked_when_idle = 0usize;

    for _seq in 0..3000usize {
        let mut t = HostNavTracker::default();
        let mut now = std::time::Instant::now();
        let mut next_nav: usize = 0x100;
        let mut active_host_url: Option<String> = None;
        let mut pending_reset_active = false;
        let mut last_approved: Option<String> = None;

        for step in 0..40usize {
            let op = next(&mut seed) % 18;
            match op {
                0 => {
                    // load_preview (returns non-null nav ptr or null)
                    let u = urls[(next(&mut seed) as usize) % urls.len()].to_string();
                    t.begin_host_load(u.clone(), now);
                    let nav = if next(&mut seed) % 5 == 0 {
                        0
                    } else {
                        let p = next_nav;
                        next_nav += 0x10;
                        p
                    };
                    t.finish_load_request(nav);
                    if nav == 0 {
                        active_host_url = None;
                        pending_reset_active = false;
                        last_approved = None;
                        if !t.host_loads.is_empty() {
                            stuck_host_loads += 1;
                        }
                        if t.host_nav_in_flight {
                            stuck_in_flight += 1;
                        }
                    } else {
                        active_host_url = Some(u);
                        pending_reset_active = true;
                        last_approved = None;
                    }
                }
                1 => {
                    // decide_action for the pending host URL (exact or fragment dropped)
                    if let Some(u) = active_host_url.clone() {
                        let action_url = if next(&mut seed) % 2 == 0 {
                            without_fragment(&u)
                        } else {
                            &u
                        };
                        let consumed = t.take_host_load(action_url, now);
                        let allowed =
                            t.decide_allow(action_url, Some(true), consumed, consumed, false, now);
                        if !allowed && consumed {
                            blocked_when_idle += 1;
                        }
                        if consumed {
                            last_approved = t.approval.pending().map(str::to_string);
                        }
                    }
                }
                2 => {
                    // Page-initiated nav (nav_type == -1) trying a URL (possibly a stale host URL)
                    let u = urls[(next(&mut seed) as usize) % urls.len()];
                    let consumed = t.take_host_load(u, now);
                    if consumed && !pending_reset_active {
                        stale_consumptions += 1;
                    }
                    let _ = t.decide_allow(u, Some(true), consumed, consumed, false, now);
                    last_approved = t.approval.pending().map(str::to_string);
                }
                3 => {
                    // Superseding non-preview main-frame nav (http/about/data/blob)
                    let u = external[(next(&mut seed) as usize) % external.len()];
                    let _ = t.decide_allow(u, Some(true), false, false, false, now);
                    active_host_url = None;
                    pending_reset_active = false;
                    last_approved = None;
                    if !t.host_loads.is_empty() {
                        stuck_host_loads += 1;
                    }
                    if t.host_nav_in_flight {
                        stuck_in_flight += 1;
                    }
                }
                4 => {
                    // Page fragment nav on committed URL
                    if !t.committed_url.is_empty() {
                        let base = without_fragment(&t.committed_url).to_string();
                        let frag = format!("{base}#s{step}");
                        let in_flight_before = t.is_host_load_in_flight(now);
                        let allowed = t.decide_allow(&frag, Some(true), false, false, false, now);
                        if !in_flight_before && !allowed {
                            blocked_when_idle += 1;
                        }
                    }
                }
                5 => {
                    // _blank (target=None) or subframe (target=Some(false)) never records approval
                    let target = if next(&mut seed) % 2 == 0 {
                        None
                    } else {
                        Some(false)
                    };
                    let u = urls[(next(&mut seed) as usize) % urls.len()];
                    let before = t.approval.pending().map(str::to_string);
                    let _ = t.decide_allow(u, target, false, false, false, now);
                    let after = t.approval.pending().map(str::to_string);
                    if before != after {
                        bad_target_approvals += 1;
                    }
                }
                6 => {
                    // NAV_TYPE_RELOAD (committed or mismatched)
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
                    // startURLSchemeTask (single-use check)
                    if let Some(u) = last_approved.take() {
                        if t.take_approved_document(&u, now) && t.take_approved_document(&u, now) {
                            double_uses += 1;
                        }
                    } else {
                        let u = urls[(next(&mut seed) as usize) % urls.len()];
                        if t.take_approved_document(u, now) && t.take_approved_document(u, now) {
                            double_uses += 1;
                        }
                    }
                }
                8 => {
                    // did_commit (matching or mismatched nav pointer)
                    let u = if next(&mut seed) % 2 == 0 {
                        urls[(next(&mut seed) as usize) % urls.len()]
                    } else {
                        external[(next(&mut seed) as usize) % external.len()]
                    };
                    t.did_commit(u.to_string());
                    active_host_url = None;
                    pending_reset_active = false;
                    last_approved = None;
                    if !t.host_loads.is_empty() {
                        stuck_host_loads += 1;
                    }
                    if t.host_nav_in_flight {
                        stuck_in_flight += 1;
                    }
                }
                9 => {
                    // did_fail (matching, mismatched, or null nav ptr): B1 keeps
                    // active host load intact on a mismatched non-zero pointer.
                    let ptr = [0, t.host_nav_ptr, 0xDEAD][(next(&mut seed) as usize) % 3];
                    let should_clear = ptr == 0 || t.host_nav_ptr == 0 || ptr == t.host_nav_ptr;
                    t.did_fail(ptr);
                    if should_clear {
                        active_host_url = None;
                        pending_reset_active = false;
                        last_approved = None;
                        if !t.host_loads.is_empty() {
                            stuck_host_loads += 1;
                        }
                        if t.host_nav_in_flight {
                            stuck_in_flight += 1;
                        }
                    }
                }
                10 => {
                    // did_finish (matching, mismatched, or null nav ptr)
                    let ptr = [0, t.host_nav_ptr, 0xDEAD][(next(&mut seed) as usize) % 3];
                    let should_clear = ptr == 0 || t.host_nav_ptr == 0 || ptr == t.host_nav_ptr;
                    t.did_finish(ptr, now);
                    if should_clear {
                        active_host_url = None;
                        pending_reset_active = false;
                        last_approved = None;
                        if !t.host_loads.is_empty() {
                            stuck_host_loads += 1;
                        }
                        if t.host_nav_in_flight {
                            stuck_in_flight += 1;
                        }
                    }
                }
                11 => {
                    // webViewWebContentProcessDidTerminate:
                    t.web_content_terminated();
                    active_host_url = None;
                    pending_reset_active = false;
                    last_approved = None;
                    if !t.host_loads.is_empty() {
                        stuck_host_loads += 1;
                    }
                    if t.host_nav_in_flight {
                        stuck_in_flight += 1;
                    }
                }
                12..=15 => {
                    // stop / reload / load_url / load_html / harness_load_html_at / go_back / go_forward
                    t.reset();
                    active_host_url = None;
                    pending_reset_active = false;
                    last_approved = None;
                    if !t.host_loads.is_empty() {
                        stuck_host_loads += 1;
                    }
                    if t.host_nav_in_flight {
                        stuck_in_flight += 1;
                    }
                }
                16 => {
                    // decide_non_allow (Block / Download) on host load
                    t.decide_non_allow(true);
                    active_host_url = None;
                    pending_reset_active = false;
                    last_approved = None;
                    if !t.host_loads.is_empty() {
                        stuck_host_loads += 1;
                    }
                    if t.host_nav_in_flight {
                        stuck_in_flight += 1;
                    }
                }
                _ => {
                    // Advance clock: expiry releases only host_nav_in_flight and
                    // host_nav_started_at (never host_loads or approval).
                    let secs = [1, 4, 5, 6][(next(&mut seed) as usize) % 4];
                    now += std::time::Duration::from_secs(secs);
                    if t.expire_if_stale(now)
                        && (t.host_nav_in_flight || t.host_nav_started_at.is_some())
                    {
                        stuck_in_flight += 1;
                    }
                }
            }
            if t.host_loads.len() > 1 {
                stuck_host_loads += 1;
            }
            if t.approval.pending().is_some_and(|p| p.contains('#')) {
                fragment_in_approval += 1;
            }
        }
    }
    assert_eq!(
        (
            stale_consumptions,
            stuck_host_loads,
            stuck_in_flight,
            bad_reload_approvals,
            bad_target_approvals,
            double_uses,
            fragment_in_approval,
            blocked_when_idle,
        ),
        (0, 0, 0, 0, 0, 0, 0, 0),
        "MacModel fuzz violations"
    );
}
