//! Ideal and slab host-nav fuzz (25000x60).

use wings_webview::policy::*;

/// Test-only helper moved out of `policy.rs` (L5): `(authority, secret)` of a
/// `hermes-preview://<authority>/<secret>/...` URL for fuzz harness tracking.
fn preview_origin_pair(url: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case(PREVIEW_SCHEME) {
        return None;
    }
    let (auth, path_and_more) = rest.split_once('/')?;
    let secret = path_and_more.split(['/', '?', '#']).next()?;
    if auth.is_empty() || secret.is_empty() {
        return None;
    }
    Some((auth, secret))
}

/// Round 9 (decision 9): 25,000 × 60 fuzz over BOTH the ideal allocator model
/// AND the real-WebKit 4-slot slab model (with `Shared`-equivalent retention),
/// asserting 0 in every violation category including `stuck_in_flight`.
#[test]
fn host_nav_r9_fuzz_25000x60_ideal_and_slab_zero_violations() {
    #[derive(Debug, Default, PartialEq, Eq)]
    struct V {
        window0_bypass: usize,
        scheme_before_provisional_bypass: usize,
        aba_prov_match: usize,
        page_consumed_host_approval: usize,
        page_stole_host_load_slot: usize,
        host_load_refused_after_ack: usize,
        stuck_in_flight: usize,
        double_use: usize,
        bad_reload_approval: usize,
        bad_target_approval: usize,
        retain_leak: usize,
    }
    struct Alloc {
        realistic_slab: bool,
        next_ideal: usize,
        free: Vec<usize>,
        refs: std::collections::HashMap<usize, usize>,
        reused: usize,
    }
    impl Alloc {
        fn new(realistic_slab: bool) -> Self {
            Self {
                realistic_slab,
                next_ideal: 0x1000,
                free: vec![0x7bfac7d000, 0x7bfac7bc00, 0x7bfac7a800, 0x7bfac79400],
                refs: Default::default(),
                reused: 0,
            }
        }
        fn alloc(&mut self) -> usize {
            if self.realistic_slab {
                let p = self.free.pop().unwrap_or_else(|| {
                    let p = self.next_ideal;
                    self.next_ideal += 0x100;
                    p
                });
                if (0x7bfac79400..0x7bfac7e000).contains(&p) {
                    self.reused += 1;
                }
                self.refs.insert(p, 1);
                p
            } else {
                let p = self.next_ideal;
                self.next_ideal += 0x100;
                self.refs.insert(p, 1);
                p
            }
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
                    if self.realistic_slab && (0x7bfac79400..=0x7bfac7d000).contains(&p) {
                        self.free.push(p);
                    }
                }
            }
        }
    }
    fn sync_ret(
        t: &HostNavTracker,
        alloc: &mut Alloc,
        rh: &mut usize,
        ra: &mut usize,
        retain_nav: bool,
    ) {
        if !retain_nav {
            return;
        }
        if *rh != t.host_nav_ptr {
            alloc.release(*rh);
            *rh = t.host_nav_ptr;
            alloc.retain(*rh);
        }
        if *ra != t.approval_nav_ptr {
            alloc.release(*ra);
            *ra = t.approval_nav_ptr;
            alloc.retain(*ra);
        }
    }

    let urls = [
        "hermes-preview://ta/sa/site/index.html",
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

    for (mode, realistic_slab, retain_nav) in
        [("ideal", false, true), ("real_webkit_slab", true, true)]
    {
        let mut seed: u64 = 0x9E_37_79_B9_7F_4A_7C_15 ^ (realistic_slab as u64 * 0xDEAD_BEEF);
        let next = |s: &mut u64| -> u64 {
            let mut x = *s;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *s = x;
            x
        };
        let mut v = V::default();
        let mut total_reused = 0usize;

        for _seq in 0..25_000usize {
            let mut alloc = Alloc::new(realistic_slab);
            let (mut rh, mut ra) = (0usize, 0usize);
            let mut t = HostNavTracker::default();
            t.did_commit(urls[0].to_string());
            let mut now = std::time::Instant::now();
            // Active host load (non-committed origin vs committed origin).
            let mut host_url: Option<String> = None;
            let mut host_ptr: usize = 0;
            let mut host_ptr_returned = false;
            let mut host_webkit_ref_live = false;
            let mut host_decided = false;
            let mut host_prov_done = false;
            let mut host_non_committed = false;
            // Racing page navigation attempting to hijack host_url.
            let mut page_ptr: usize = 0;
            let mut page_webkit_ref_live = false;
            let mut page_decided_on_host_url = false;
            let mut page_prov_done = false;

            let clear_host = |host_url: &mut Option<String>,
                              host_ptr: &mut usize,
                              host_ptr_returned: &mut bool,
                              host_webkit_ref_live: &mut bool,
                              host_decided: &mut bool,
                              host_prov_done: &mut bool,
                              alloc: &mut Alloc| {
                if *host_webkit_ref_live {
                    alloc.release(*host_ptr);
                    *host_webkit_ref_live = false;
                }
                *host_url = None;
                *host_ptr = 0;
                *host_ptr_returned = false;
                *host_decided = false;
                *host_prov_done = false;
            };
            let clear_page = |page_ptr: &mut usize,
                              page_webkit_ref_live: &mut bool,
                              page_decided_on_host_url: &mut bool,
                              page_prov_done: &mut bool,
                              alloc: &mut Alloc| {
                if *page_webkit_ref_live {
                    alloc.release(*page_ptr);
                    *page_webkit_ref_live = false;
                }
                *page_ptr = 0;
                *page_decided_on_host_url = false;
                *page_prov_done = false;
            };

            for _step in 0..60usize {
                let op = next(&mut seed) % 14;
                match op {
                    0 => {
                        // Start/supersede host load (possibly leaving loadRequest: unreturned = window0).
                        clear_host(
                            &mut host_url,
                            &mut host_ptr,
                            &mut host_ptr_returned,
                            &mut host_webkit_ref_live,
                            &mut host_decided,
                            &mut host_prov_done,
                            &mut alloc,
                        );
                        let u =
                            urls[1 + ((next(&mut seed) as usize) % (urls.len() - 1))].to_string();
                        t.begin_host_load(u.clone(), now);
                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                        host_non_committed =
                            preview_origin_pair(&t.committed_url) != preview_origin_pair(&u);
                        let nil_ret = next(&mut seed) % 8 == 0;
                        let defer_return = !nil_ret && next(&mut seed) % 4 == 0;
                        if nil_ret {
                            t.finish_load_request(0);
                            sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                            if t.host_nav_in_flight || !t.host_loads.is_empty() {
                                v.stuck_in_flight += 1;
                            }
                        } else {
                            let p = alloc.alloc();
                            host_ptr = p;
                            host_webkit_ref_live = true;
                            host_url = Some(u);
                            if !defer_return {
                                t.finish_load_request(p);
                                host_ptr_returned = true;
                                sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                            }
                        }
                    }
                    1 => {
                        // Return deferred loadRequest: (closes window0).
                        if host_ptr != 0 && !host_ptr_returned {
                            t.finish_load_request(host_ptr);
                            host_ptr_returned = true;
                            sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                        }
                    }
                    2 => {
                        // Host decide_action.
                        if let Some(u) = host_url.clone()
                            && !host_decided
                        {
                            let action_u = if next(&mut seed) % 2 == 0 {
                                without_fragment(&u)
                            } else {
                                &u
                            };
                            let matched = t.take_host_load(action_u, now);
                            if !matched {
                                v.host_load_refused_after_ack += 1;
                            } else {
                                let _ =
                                    t.decide_allow(action_u, Some(true), true, true, false, now);
                                host_decided = true;
                                sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                            }
                        }
                    }
                    3 => {
                        // Racing page submits pending host URL (decide_action + optional provisional + scheme).
                        if let Some(u) = host_url.clone() {
                            clear_page(
                                &mut page_ptr,
                                &mut page_webkit_ref_live,
                                &mut page_decided_on_host_url,
                                &mut page_prov_done,
                                &mut alloc,
                            );
                            let p = alloc.alloc();
                            page_ptr = p;
                            page_webkit_ref_live = true;
                            let matched = t.take_host_load(&u, now);
                            if matched {
                                let _ = t.decide_allow(&u, Some(true), true, true, false, now);
                                sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                                page_decided_on_host_url = true;
                                if t.host_loads.is_empty() && !host_prov_done {
                                    v.page_stole_host_load_slot += 1;
                                }
                                let sub = next(&mut seed) % 3;
                                if sub == 0 {
                                    // Window0 or mismatched provisional start.
                                    let was_window0 = !host_ptr_returned;
                                    let was_aba = !host_webkit_ref_live && p == host_ptr;
                                    let pm = t.did_start_provisional(p);
                                    sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                                    page_prov_done = true;
                                    if pm && (p != host_ptr || was_aba) {
                                        v.aba_prov_match += 1;
                                    }
                                    if t.take_approved_document(&u, now) {
                                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                                        if host_non_committed {
                                            v.page_consumed_host_approval += 1;
                                            if was_window0 {
                                                v.window0_bypass += 1;
                                            }
                                        }
                                    }
                                } else if sub == 1 {
                                    // Scheme task BEFORE did_start_provisional.
                                    if t.take_approved_document(&u, now) {
                                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                                        if host_non_committed {
                                            v.scheme_before_provisional_bypass += 1;
                                            v.page_consumed_host_approval += 1;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    4 => {
                        // Host did_start_provisional.
                        if host_ptr != 0 && host_ptr_returned && host_decided && !host_prov_done {
                            let ok = t.did_start_provisional(host_ptr);
                            host_prov_done = true;
                            sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                            if ok && t.host_nav_started_at.is_some() {
                                v.stuck_in_flight += 1;
                            }
                        }
                    }
                    5 => {
                        // Host startURLSchemeTask (single-use).
                        if let Some(u) = host_url.clone()
                            && host_prov_done
                            && t.take_approved_document(&u, now)
                        {
                            sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                            if t.take_approved_document(&u, now) {
                                v.double_use += 1;
                            }
                        }
                    }
                    6 => {
                        // Pre-provisional silent drop: WebKit releases host_ptr
                        // (only possible once loadRequest: has returned it); clock advances 5 s.
                        if host_ptr != 0 && host_ptr_returned && !host_prov_done {
                            if host_webkit_ref_live {
                                alloc.release(host_ptr);
                                host_webkit_ref_live = false;
                            }
                            now += HOST_NAV_TIMEOUT;
                            let _ = t.expire_if_stale(now);
                            sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                            if t.host_nav_in_flight || t.host_nav_started_at.is_some() {
                                v.stuck_in_flight += 1;
                            }
                        }
                    }
                    7 => {
                        // did_commit.
                        if let Some(u) = host_url.clone() {
                            t.did_commit(u);
                        } else {
                            t.did_commit(urls[0].to_string());
                        }
                        clear_host(
                            &mut host_url,
                            &mut host_ptr,
                            &mut host_ptr_returned,
                            &mut host_webkit_ref_live,
                            &mut host_decided,
                            &mut host_prov_done,
                            &mut alloc,
                        );
                        clear_page(
                            &mut page_ptr,
                            &mut page_webkit_ref_live,
                            &mut page_decided_on_host_url,
                            &mut page_prov_done,
                            &mut alloc,
                        );
                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                        if t.host_nav_in_flight
                            || !t.host_loads.is_empty()
                            || t.approval.pending().is_some()
                        {
                            v.stuck_in_flight += 1;
                        }
                    }
                    8 => {
                        // did_fail.
                        t.did_fail(host_ptr);
                        clear_host(
                            &mut host_url,
                            &mut host_ptr,
                            &mut host_ptr_returned,
                            &mut host_webkit_ref_live,
                            &mut host_decided,
                            &mut host_prov_done,
                            &mut alloc,
                        );
                        clear_page(
                            &mut page_ptr,
                            &mut page_webkit_ref_live,
                            &mut page_decided_on_host_url,
                            &mut page_prov_done,
                            &mut alloc,
                        );
                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                        if t.host_nav_in_flight
                            || !t.host_loads.is_empty()
                            || t.approval.pending().is_some()
                        {
                            v.stuck_in_flight += 1;
                        }
                    }
                    9 => {
                        // did_finish (matching, mismatched, or null).
                        let ptr = match next(&mut seed) % 3 {
                            0 => 0,
                            1 => host_ptr,
                            _ => 0xDEAD,
                        };
                        let clears = ptr == 0 || t.host_nav_ptr == 0 || ptr == t.host_nav_ptr;
                        t.did_finish(ptr, now);
                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                        if clears {
                            clear_host(
                                &mut host_url,
                                &mut host_ptr,
                                &mut host_ptr_returned,
                                &mut host_webkit_ref_live,
                                &mut host_decided,
                                &mut host_prov_done,
                                &mut alloc,
                            );
                            if t.host_nav_in_flight
                                || !t.host_loads.is_empty()
                                || t.approval.pending().is_some()
                            {
                                v.stuck_in_flight += 1;
                            }
                        }
                    }
                    10 => {
                        // Superseding non-preview main-frame nav / reset / web_content_terminated.
                        if next(&mut seed) % 2 == 0 {
                            let u = external[(next(&mut seed) as usize) % external.len()];
                            let _ = t.decide_allow(u, Some(true), false, false, false, now);
                        } else {
                            t.web_content_terminated();
                        }
                        clear_host(
                            &mut host_url,
                            &mut host_ptr,
                            &mut host_ptr_returned,
                            &mut host_webkit_ref_live,
                            &mut host_decided,
                            &mut host_prov_done,
                            &mut alloc,
                        );
                        clear_page(
                            &mut page_ptr,
                            &mut page_webkit_ref_live,
                            &mut page_decided_on_host_url,
                            &mut page_prov_done,
                            &mut alloc,
                        );
                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                        if t.host_nav_in_flight
                            || !t.host_loads.is_empty()
                            || t.approval.pending().is_some()
                        {
                            v.stuck_in_flight += 1;
                        }
                    }
                    11 => {
                        // _blank / subframe never changes approval.
                        let target = if next(&mut seed) % 2 == 0 {
                            None
                        } else {
                            Some(false)
                        };
                        let before = t.approval.pending().map(str::to_string);
                        let _ = t.decide_allow(urls[1], target, false, false, false, now);
                        if before != t.approval.pending().map(str::to_string) {
                            v.bad_target_approval += 1;
                        }
                    }
                    12 => {
                        // Mismatched reload never approves target (and resets in-flight host load).
                        let before = t.approval.pending().map(str::to_string);
                        let u = urls[1 + ((next(&mut seed) as usize) % (urls.len() - 1))];
                        let committed = t.committed_url.clone();
                        let _ = t.decide_allow(u, Some(true), true, false, true, now);
                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                        let after = t.approval.pending().map(str::to_string);
                        let mismatch =
                            committed.is_empty() || !same_url_without_fragment(&committed, u);
                        if mismatch {
                            clear_host(
                                &mut host_url,
                                &mut host_ptr,
                                &mut host_ptr_returned,
                                &mut host_webkit_ref_live,
                                &mut host_decided,
                                &mut host_prov_done,
                                &mut alloc,
                            );
                            if after.is_some() && after != before {
                                v.bad_reload_approval += 1;
                            }
                        }
                    }
                    _ => {
                        // Slow clock advance.
                        let secs = [0, 4, 5, 6, 10, 30][(next(&mut seed) as usize) % 6];
                        now += std::time::Duration::from_secs(secs);
                        let _ = t.expire_if_stale(now);
                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
                    }
                }
            }
            // Teardown: verify 1:1 retain/release balance (0 leaks).
            t.reset();
            sync_ret(&t, &mut alloc, &mut rh, &mut ra, retain_nav);
            clear_host(
                &mut host_url,
                &mut host_ptr,
                &mut host_ptr_returned,
                &mut host_webkit_ref_live,
                &mut host_decided,
                &mut host_prov_done,
                &mut alloc,
            );
            clear_page(
                &mut page_ptr,
                &mut page_webkit_ref_live,
                &mut page_decided_on_host_url,
                &mut page_prov_done,
                &mut alloc,
            );
            if !alloc.refs.is_empty() {
                v.retain_leak += 1;
            }
            total_reused += alloc.reused;
        }
        println!("R9_FUZZ[{mode}]: reused={total_reused} {v:?}");
        if retain_nav {
            assert_eq!(v, V::default(), "R9 fuzz ({mode}) found violations");
        }
    }
}
