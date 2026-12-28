//! Host-nav redirect fuzz (50000x80).

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use wings_webview::policy::*;

fn file_url(p: &Path) -> String {
    url::Url::from_file_path(p).unwrap().to_string()
}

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

/// Round 10 (W1, W2, W4): 50,000 × 80 SplitMix64 fuzz with 3-attacker
/// adversary (racing page, redirect chain, pre-return stale expiry) across
/// BOTH allocators (`ideal` and `slab_4slot`) AND BOTH WebKit orderings
/// (`ordering_kept` and `ordering_violated`). Asserts 0 in every violation
/// category including `host_nav_before_decide_refused`,
/// `redirect_to_local_escape`, and `violated_order_approval_steal`.
#[test]
fn host_nav_r10_fuzz_50000x80_both_allocators_ordering_kept_and_violated() {
    #[derive(Debug, Default, PartialEq, Eq)]
    struct V {
        window0_bypass: usize,
        scheme_before_provisional_bypass: usize,
        aba_prov_match: usize,
        page_consumed_host_approval: usize,
        violated_order_approval_steal: usize,
        page_stole_host_load_slot: usize,
        host_nav_before_decide_refused: usize,
        redirect_to_local_escape: usize,
        stuck_in_flight: usize,
        double_use: usize,
        bad_reload_approval: usize,
        bad_target_approval: usize,
        retain_leak: usize,
    }
    struct Alloc {
        slab: bool,
        next_ideal: usize,
        free: Vec<usize>,
        refs: std::collections::HashMap<usize, usize>,
        reused: usize,
    }
    impl Alloc {
        fn new(slab: bool) -> Self {
            Self {
                slab,
                next_ideal: 0x1000,
                free: vec![0x7bfac7d000, 0x7bfac7bc00, 0x7bfac7a800, 0x7bfac79400],
                refs: Default::default(),
                reused: 0,
            }
        }
        fn alloc(&mut self) -> usize {
            let p = if self.slab {
                let p = self.free.pop().unwrap_or_else(|| {
                    let p = self.next_ideal;
                    self.next_ideal += 0x100;
                    p
                });
                if (0x7bfac79400..0x7bfac7e000).contains(&p) {
                    self.reused += 1;
                }
                p
            } else {
                let p = self.next_ideal;
                self.next_ideal += 0x100;
                p
            };
            self.refs.insert(p, 1);
            p
        }
        fn retain(&mut self, p: usize) {
            if p != 0 {
                *self
                    .refs
                    .get_mut(&p)
                    .expect("cannot retain freed WKNavigation") += 1;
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
                    if self.slab && (0x7bfac79400..=0x7bfac7d000).contains(&p) {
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
        rt: &mut Vec<usize>,
    ) {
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
        rt.retain(|p| {
            let keep = t.tainted_nav_ptrs.contains(p);
            if !keep {
                alloc.release(*p);
            }
            keep
        });
        for &p in &t.tainted_nav_ptrs {
            if !rt.contains(&p) {
                alloc.retain(p);
                rt.push(p);
            }
        }
    }
    fn splitmix64(state: &mut u64) -> u64 {
        *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = *state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    let urls = [
        "hermes-preview://ta/sa/site/index.html",
        "hermes-preview://tb/sb/other/page.html",
        "hermes-preview://tb/sb/other/page.html?id=3#part",
        "hermes-preview://tc/sc/third/doc.html#top",
    ];
    let external = [
        "http://attacker.example/redir",
        "https://attacker.example/redir",
        "about:blank",
        "data:text/html,x",
        "blob:https://attacker.example/1",
        "javascript:void(0)",
    ];
    let fx = fixture("r10-fuzz");
    let ctx = fx.ctx();
    let outside = fx.at("outside/secret.html");
    fs::create_dir_all(outside.parent().unwrap()).unwrap();
    fs::write(&outside, "<h1>OUTSIDE</h1>").unwrap();
    let outside_url = url::Url::from_file_path(fs::canonicalize(&outside).unwrap())
        .unwrap()
        .to_string();
    let (mut gate, a_real_url) = preview_gate(&fx.at("A/index.html"), &ctx);
    gate.did_navigate(&a_real_url, &ctx);

    for (mode, slab, violate_order) in [
        ("ideal_kept", false, false),
        ("ideal_violated", false, true),
        ("slab4_kept", true, false),
        ("slab4_violated", true, true),
    ] {
        let mut seed: u64 = 0xCAFE_BABE_1234_5678
            ^ (slab as u64 * 0xDEAD_BEEF_0000_0001)
            ^ (violate_order as u64 * 0x1357_9BDF_2468_ACE0);
        let mut v = V::default();
        let mut total_reused = 0usize;
        let mut redirect_blocked = 0usize;
        let mut post_prov_silent_drops = 0usize;
        let mut same_origin_unkeyed_hits = 0usize;

        for _seq in 0..50_000usize {
            let mut alloc = Alloc::new(slab);
            let (mut rh, mut ra) = (0usize, 0usize);
            let mut rt: Vec<usize> = Vec::new();
            let mut t = HostNavTracker::default();
            t.did_commit(urls[0].to_string());
            let mut now = std::time::Instant::now();

            let mut host_url: Option<String> = None;
            let mut host_ptr = 0usize;
            let mut host_ptr_returned = false;
            let mut host_webkit_live = false;
            let mut host_decided = false;
            let mut host_prov_done = false;
            let mut host_non_committed = false;
            let mut page_ptr = 0usize;
            let mut page_webkit_live = false;
            let mut redir_ptr = 0usize;
            let mut redir_webkit_live = false;

            let clear_host = |host_url: &mut Option<String>,
                              host_ptr: &mut usize,
                              host_ptr_returned: &mut bool,
                              host_webkit_live: &mut bool,
                              host_decided: &mut bool,
                              host_prov_done: &mut bool,
                              alloc: &mut Alloc| {
                if *host_webkit_live {
                    alloc.release(*host_ptr);
                    *host_webkit_live = false;
                }
                *host_url = None;
                *host_ptr = 0;
                *host_ptr_returned = false;
                *host_decided = false;
                *host_prov_done = false;
            };
            let clear_page =
                |page_ptr: &mut usize, page_webkit_live: &mut bool, alloc: &mut Alloc| {
                    if *page_webkit_live {
                        alloc.release(*page_ptr);
                        *page_webkit_live = false;
                    }
                    *page_ptr = 0;
                };
            let clear_redir =
                |redir_ptr: &mut usize, redir_webkit_live: &mut bool, alloc: &mut Alloc| {
                    if *redir_webkit_live {
                        alloc.release(*redir_ptr);
                        *redir_webkit_live = false;
                    }
                    *redir_ptr = 0;
                };

            for _step in 0..80usize {
                let op = splitmix64(&mut seed) % 16;
                match op {
                    0 => {
                        // Start/supersede host load (possibly deferred return OR pre-return expiry).
                        clear_host(
                            &mut host_url,
                            &mut host_ptr,
                            &mut host_ptr_returned,
                            &mut host_webkit_live,
                            &mut host_decided,
                            &mut host_prov_done,
                            &mut alloc,
                        );
                        let u = urls[1 + ((splitmix64(&mut seed) as usize) % (urls.len() - 1))]
                            .to_string();
                        t.begin_host_load(u.clone(), now);
                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        host_non_committed =
                            preview_origin_pair(&t.committed_url) != preview_origin_pair(&u);
                        let nil_ret = splitmix64(&mut seed).is_multiple_of(10);
                        let defer_return = !nil_ret && splitmix64(&mut seed).is_multiple_of(3);
                        let expire_before_return =
                            !nil_ret && splitmix64(&mut seed).is_multiple_of(4);
                        if nil_ret {
                            t.finish_load_request(0);
                            sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                            if t.host_nav_in_flight || !t.host_loads.is_empty() {
                                v.stuck_in_flight += 1;
                            }
                        } else {
                            let p = alloc.alloc();
                            host_ptr = p;
                            host_webkit_live = true;
                            host_url = Some(u);
                            if expire_before_return {
                                now += HOST_NAV_TIMEOUT;
                                let _ = t.expire_if_stale(now);
                            }
                            if !defer_return {
                                t.finish_load_request(p);
                                host_ptr_returned = true;
                                sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                            }
                        }
                    }
                    1 => {
                        // Deferred finish_load_request return.
                        if host_ptr != 0 && !host_ptr_returned {
                            t.finish_load_request(host_ptr);
                            host_ptr_returned = true;
                            sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        }
                    }
                    2 => {
                        // Host decide_action (must never fail closed after ack!).
                        if let Some(u) = host_url.clone()
                            && !host_decided
                        {
                            let action_u = if splitmix64(&mut seed).is_multiple_of(2) {
                                without_fragment(&u)
                            } else {
                                &u
                            };
                            let matched = t.matches_host_load(action_u, now);
                            if !matched {
                                v.host_nav_before_decide_refused += 1;
                            } else {
                                let _ =
                                    t.decide_allow(action_u, Some(true), true, true, false, now);
                                host_decided = true;
                                sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                            }
                        }
                    }
                    3 => {
                        // Racing page tries to hijack host_url.
                        if let Some(u) = host_url.clone() {
                            clear_page(&mut page_ptr, &mut page_webkit_live, &mut alloc);
                            let p = alloc.alloc();
                            page_ptr = p;
                            page_webkit_live = true;
                            let matched = t.matches_host_load(&u, now);
                            if matched {
                                let _ = t.decide_allow(&u, Some(true), true, true, false, now);
                                sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                                if t.host_loads.is_empty() && !host_prov_done {
                                    v.page_stole_host_load_slot += 1;
                                }
                                let sub = splitmix64(&mut seed) % 3;
                                if sub == 0 {
                                    let was_window0 = !host_ptr_returned;
                                    let was_aba = !host_webkit_live && p == host_ptr;
                                    let pm = t.did_start_provisional(p);
                                    sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                                    if pm && (p != host_ptr || was_aba) {
                                        v.aba_prov_match += 1;
                                    }
                                    if t.take_approved_document_for(p, &u, now) {
                                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                                        if host_non_committed {
                                            v.page_consumed_host_approval += 1;
                                            if was_window0 {
                                                v.window0_bypass += 1;
                                            }
                                        }
                                    }
                                } else if sub == 1 && t.take_approved_document_for(p, &u, now) {
                                    sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                                    if host_non_committed {
                                        v.scheme_before_provisional_bypass += 1;
                                        v.page_consumed_host_approval += 1;
                                    }
                                }
                            } else if violate_order && host_prov_done {
                                // Violated WebKit ordering: page's scheme task fires directly
                                // with page's own nav_ptr (or 0) AFTER host provisional start!
                                let bad_ptr = if splitmix64(&mut seed).is_multiple_of(2) {
                                    p
                                } else {
                                    0
                                };
                                if t.take_approved_document_for(bad_ptr, &u, now) {
                                    if host_non_committed {
                                        v.violated_order_approval_steal += 1;
                                    } else {
                                        same_origin_unkeyed_hits += 1;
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
                            sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                            if !ok {
                                v.host_nav_before_decide_refused += 1;
                            } else if t.host_nav_started_at.is_some() {
                                v.stuck_in_flight += 1;
                            }
                        }
                    }
                    5 => {
                        // Host startURLSchemeTask (keyed by host_ptr, single-use).
                        if let Some(u) = host_url.clone()
                            && host_prov_done
                        {
                            if violate_order {
                                // Inject an unauthorized page task for the exact same URL first.
                                clear_page(&mut page_ptr, &mut page_webkit_live, &mut alloc);
                                let bad_p = alloc.alloc();
                                page_ptr = bad_p;
                                page_webkit_live = true;
                                if t.take_approved_document_for(bad_p, &u, now) {
                                    v.violated_order_approval_steal += 1;
                                }
                            }
                            if t.take_approved_document_for(host_ptr, &u, now) {
                                sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                                if t.take_approved_document_for(host_ptr, &u, now) {
                                    v.double_use += 1;
                                }
                            }
                        }
                    }
                    6 => {
                        // Pre-provisional silent drop.
                        if host_ptr != 0 && host_ptr_returned && !host_prov_done {
                            if host_webkit_live {
                                alloc.release(host_ptr);
                                host_webkit_live = false;
                            }
                            now += HOST_NAV_TIMEOUT;
                            let _ = t.expire_if_stale(now);
                            sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                            if t.host_nav_in_flight || t.host_nav_started_at.is_some() {
                                v.stuck_in_flight += 1;
                            }
                        } else if host_prov_done {
                            post_prov_silent_drops += 1;
                        }
                    }
                    7 => {
                        // Redirect-chain adversary: non-local hop followed by file: or preview: target.
                        let hop = external[(splitmix64(&mut seed) as usize) % external.len()];
                        let _ = t.decide_allow(hop, Some(true), false, false, false, now);
                        clear_host(
                            &mut host_url,
                            &mut host_ptr,
                            &mut host_ptr_returned,
                            &mut host_webkit_live,
                            &mut host_decided,
                            &mut host_prov_done,
                            &mut alloc,
                        );
                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        let target = if splitmix64(&mut seed).is_multiple_of(2) {
                            outside_url.as_str()
                        } else {
                            a_real_url.as_str()
                        };
                        let fh = splitmix64(&mut seed).is_multiple_of(2);
                        let dec = decide_navigation_in_chain(
                            &NavRequest {
                                url: target,
                                main_frame: true,
                                from_host: fh,
                                download: false,
                            },
                            &gate,
                            &ctx,
                            t.is_chain_tainted(&a_real_url, fh),
                        );
                        if dec != NavDecision::Block(NavBlock::FileNotAllowed) {
                            v.redirect_to_local_escape += 1;
                        } else {
                            redirect_blocked += 1;
                        }
                    }
                    8 => {
                        // Server-redirect adversary on a fresh WKNavigation pointer.
                        clear_redir(&mut redir_ptr, &mut redir_webkit_live, &mut alloc);
                        let p = alloc.alloc();
                        redir_ptr = p;
                        redir_webkit_live = true;
                        t.did_server_redirect(p, &outside_url);
                        clear_host(
                            &mut host_url,
                            &mut host_ptr,
                            &mut host_ptr_returned,
                            &mut host_webkit_live,
                            &mut host_decided,
                            &mut host_prov_done,
                            &mut alloc,
                        );
                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        let dec = decide_navigation_in_chain(
                            &NavRequest {
                                url: &outside_url,
                                main_frame: true,
                                from_host: true,
                                download: false,
                            },
                            &gate,
                            &ctx,
                            t.is_chain_tainted(&a_real_url, true),
                        );
                        if dec != NavDecision::Block(NavBlock::FileNotAllowed)
                            || t.did_start_provisional(p)
                        {
                            v.redirect_to_local_escape += 1;
                        } else {
                            redirect_blocked += 1;
                        }
                    }
                    9 => {
                        // did_commit.
                        let u = host_url.clone().unwrap_or_else(|| urls[0].to_string());
                        t.did_commit(u);
                        clear_host(
                            &mut host_url,
                            &mut host_ptr,
                            &mut host_ptr_returned,
                            &mut host_webkit_live,
                            &mut host_decided,
                            &mut host_prov_done,
                            &mut alloc,
                        );
                        clear_page(&mut page_ptr, &mut page_webkit_live, &mut alloc);
                        clear_redir(&mut redir_ptr, &mut redir_webkit_live, &mut alloc);
                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        if t.host_nav_in_flight
                            || !t.host_loads.is_empty()
                            || t.approval.pending().is_some()
                        {
                            v.stuck_in_flight += 1;
                        }
                    }
                    10 => {
                        // did_fail.
                        t.did_fail(host_ptr);
                        clear_host(
                            &mut host_url,
                            &mut host_ptr,
                            &mut host_ptr_returned,
                            &mut host_webkit_live,
                            &mut host_decided,
                            &mut host_prov_done,
                            &mut alloc,
                        );
                        clear_page(&mut page_ptr, &mut page_webkit_live, &mut alloc);
                        clear_redir(&mut redir_ptr, &mut redir_webkit_live, &mut alloc);
                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        if t.host_nav_in_flight
                            || !t.host_loads.is_empty()
                            || t.approval.pending().is_some()
                        {
                            v.stuck_in_flight += 1;
                        }
                    }
                    11 => {
                        // did_finish.
                        let ptr = match splitmix64(&mut seed) % 4 {
                            0 => 0,
                            1 => host_ptr,
                            2 => redir_ptr,
                            _ => 0xDEAD,
                        };
                        let clears = ptr == 0 || t.host_nav_ptr == 0 || ptr == t.host_nav_ptr;
                        t.did_finish(ptr, now);
                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        if clears {
                            clear_host(
                                &mut host_url,
                                &mut host_ptr,
                                &mut host_ptr_returned,
                                &mut host_webkit_live,
                                &mut host_decided,
                                &mut host_prov_done,
                                &mut alloc,
                            );
                            clear_redir(&mut redir_ptr, &mut redir_webkit_live, &mut alloc);
                            if t.host_nav_in_flight
                                || !t.host_loads.is_empty()
                                || t.approval.pending().is_some()
                            {
                                v.stuck_in_flight += 1;
                            }
                        } else if ptr == redir_ptr {
                            clear_redir(&mut redir_ptr, &mut redir_webkit_live, &mut alloc);
                        }
                    }
                    12 => {
                        // web_content_terminated.
                        t.web_content_terminated();
                        clear_host(
                            &mut host_url,
                            &mut host_ptr,
                            &mut host_ptr_returned,
                            &mut host_webkit_live,
                            &mut host_decided,
                            &mut host_prov_done,
                            &mut alloc,
                        );
                        clear_page(&mut page_ptr, &mut page_webkit_live, &mut alloc);
                        clear_redir(&mut redir_ptr, &mut redir_webkit_live, &mut alloc);
                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        if t.host_nav_in_flight
                            || !t.host_loads.is_empty()
                            || t.approval.pending().is_some()
                        {
                            v.stuck_in_flight += 1;
                        }
                    }
                    13 => {
                        // _blank / subframe never alters approval.
                        let target = if splitmix64(&mut seed).is_multiple_of(2) {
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
                    14 => {
                        // Mismatched reload never approves target.
                        let before = t.approval.pending().map(str::to_string);
                        let u = urls[1 + ((splitmix64(&mut seed) as usize) % (urls.len() - 1))];
                        let committed = t.committed_url.clone();
                        let _ = t.decide_allow(u, Some(true), true, false, true, now);
                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        let after = t.approval.pending().map(str::to_string);
                        if committed.is_empty() || !same_url_without_fragment(&committed, u) {
                            clear_host(
                                &mut host_url,
                                &mut host_ptr,
                                &mut host_ptr_returned,
                                &mut host_webkit_live,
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
                        // Clock advance.
                        let secs = [0, 4, 5, 6, 10, 30][(splitmix64(&mut seed) as usize) % 6];
                        now += std::time::Duration::from_secs(secs);
                        let _ = t.expire_if_stale(now);
                        sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                    }
                }
            }
            // Teardown: verify 0 leaked retained WKNavigation objects.
            t.reset();
            sync_ret(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
            clear_host(
                &mut host_url,
                &mut host_ptr,
                &mut host_ptr_returned,
                &mut host_webkit_live,
                &mut host_decided,
                &mut host_prov_done,
                &mut alloc,
            );
            clear_page(&mut page_ptr, &mut page_webkit_live, &mut alloc);
            clear_redir(&mut redir_ptr, &mut redir_webkit_live, &mut alloc);
            if !alloc.refs.is_empty() {
                v.retain_leak += 1;
            }
            total_reused += alloc.reused;
        }
        println!(
            "R10_FUZZ[{mode}]: seqs=50000 steps=80 reused={total_reused} redirect_blocked={redirect_blocked} post_prov_silent_drops={post_prov_silent_drops} same_origin_unkeyed={same_origin_unkeyed_hits} {v:?}"
        );
        assert_eq!(v, V::default(), "R10 fuzz ({mode}) found violations");
    }
}
