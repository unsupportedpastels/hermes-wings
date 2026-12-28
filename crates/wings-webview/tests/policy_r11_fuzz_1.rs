//! 8-cell host-nav fuzz (S1/S2 x ideal/slab2).
#![cfg(unix)]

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

/// B6: the review's 2-seed fuzz (S1, S2) x (ideal, slab2) x (violate=false, true)
/// — all 8 cells x 25,000 x 60, incl. S2/slab2 — at 0 escapes everywhere.
#[cfg(unix)]
#[test]
fn r11_b6_fuzz_s1_s2_ideal_and_slab2_all_8_cells() {
    #[derive(Debug, Default, PartialEq, Eq)]
    struct Stats {
        window0: usize,
        scheme_before_prov: usize,
        aba_match: usize,
        non_committed_steal: usize,
        same_origin_unkeyed_null: usize,
        same_origin_unkeyed_nonzero: usize,
        host_refused: usize,
        redir_escape_normal: usize,
        redir_escape_overlap_supersede: usize,
        redir_escape_overlap_wct: usize,
        redir_escape_overlap_other_fail: usize,
        double_use: usize,
        retain_leak: usize,
    }
    struct SlabAlloc {
        slots: usize,
        next: usize,
        free: Vec<usize>,
        refs: std::collections::HashMap<usize, usize>,
        reused: usize,
    }
    impl SlabAlloc {
        fn new(slots: usize) -> Self {
            let free = (0..slots).map(|i| 0x5000_0000 + i * 0x100).collect();
            Self {
                slots,
                next: 0x6000_0000,
                free,
                refs: Default::default(),
                reused: 0,
            }
        }
        fn alloc(&mut self) -> usize {
            let p = if self.slots > 0 && !self.free.is_empty() {
                self.reused += 1;
                self.free.pop().unwrap()
            } else {
                let p = self.next;
                self.next += 0x100;
                p
            };
            self.refs.insert(p, 1);
            p
        }
        fn retain(&mut self, p: usize) {
            if p != 0 {
                *self.refs.get_mut(&p).expect("UAF retain") += 1;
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
                    if self.slots > 0 && p >= 0x5000_0000 && p < 0x5000_0000 + self.slots * 0x100 {
                        self.free.push(p);
                    }
                }
            }
        }
    }
    fn sync(
        t: &HostNavTracker,
        a: &mut SlabAlloc,
        rh: &mut usize,
        ra: &mut usize,
        rt: &mut Vec<usize>,
    ) {
        if *rh != t.host_nav_ptr {
            a.release(*rh);
            *rh = t.host_nav_ptr;
            a.retain(*rh);
        }
        if *ra != t.approval_nav_ptr {
            a.release(*ra);
            *ra = t.approval_nav_ptr;
            a.retain(*ra);
        }
        rt.retain(|p| {
            let keep = t.tainted_nav_ptrs.contains(p);
            if !keep {
                a.release(*p);
            }
            keep
        });
        for &p in &t.tainted_nav_ptrs {
            if !rt.contains(&p) {
                a.retain(p);
                rt.push(p);
            }
        }
    }
    fn rng(s: &mut u64) -> u64 {
        *s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = *s;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    let fx = fixture("r11-fuzz8");
    let (ctx, gate, _a_path, _a2_path, _out_path, a_url, a2_url, b_url, out_url) =
        r11_setup_ab(&fx);
    let urls = [a_url.as_str(), a2_url.as_str(), b_url.as_str()];
    let hops = [
        "http://e.example/1",
        "https://e.example/2",
        "about:blank",
        "data:text/html,x",
        "blob:https://e.example/3",
    ];

    for (seed_name, base_seed) in [
        ("S1", 0xA11C_E202_6121_7001u64),
        ("S2", 0xB0B0_2026_1217_0002u64),
    ] {
        for (alloc_name, slots) in [("ideal", 0usize), ("slab2", 2usize)] {
            for violate in [false, true] {
                let mut s =
                    base_seed ^ (slots as u64 * 0x55AA_55AA) ^ (violate as u64 * 0xF00D_CAFE);
                let mut st = Stats::default();
                let mut total_reused = 0usize;
                let mut redirect_blocked = 0usize;
                for _seq in 0..25_000usize {
                    let mut alloc = SlabAlloc::new(slots);
                    let (mut rh, mut ra) = (0usize, 0usize);
                    let mut rt = Vec::new();
                    let mut t = HostNavTracker::default();
                    t.did_commit(a_url.clone());
                    let mut now = std::time::Instant::now();
                    let mut h_url: Option<String> = None;
                    let mut h_ptr = 0usize;
                    let mut h_ret = false;
                    let mut h_dec = false;
                    let mut h_prov = false;
                    let mut h_non_comm = false;
                    let mut h_live = false;
                    let mut redir_live = 0usize;
                    let mut redir_in_flight = false;

                    for _step in 0..60usize {
                        match rng(&mut s) % 15 {
                            0 => {
                                if h_live {
                                    alloc.release(h_ptr);
                                }
                                let base_u = urls[1 + (rng(&mut s) as usize % 2)];
                                h_non_comm = preview_origin_pair(&t.committed_url)
                                    != preview_origin_pair(base_u);
                                let u = t.begin_host_load_with_cap(base_u, now);
                                sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                                if redir_in_flight {
                                    let d = decide_navigation_in_chain(
                                        &NavRequest {
                                            url: &out_url,
                                            main_frame: true,
                                            from_host: false,
                                            download: false,
                                        },
                                        &gate,
                                        &ctx,
                                        t.is_chain_tainted(&a_url, false),
                                    );
                                    if d != NavDecision::Block(NavBlock::FileNotAllowed) {
                                        st.redir_escape_overlap_supersede += 1;
                                    }
                                    redir_in_flight = false;
                                }
                                let p = alloc.alloc();
                                h_ptr = p;
                                h_live = true;
                                h_url = Some(u);
                                h_dec = false;
                                h_prov = false;
                                if rng(&mut s).is_multiple_of(3) {
                                    now += HOST_NAV_TIMEOUT;
                                    let _ = t.expire_if_stale(now);
                                }
                                if !rng(&mut s).is_multiple_of(3) {
                                    t.finish_load_request(p);
                                    h_ret = true;
                                    sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                                } else {
                                    h_ret = false;
                                }
                            }
                            1 => {
                                if h_ptr != 0 && !h_ret {
                                    t.finish_load_request(h_ptr);
                                    h_ret = true;
                                    sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                                }
                            }
                            2 => {
                                if let Some(u) = h_url.clone()
                                    && !h_dec
                                {
                                    if !t.matches_host_load_cap(&u, now) {
                                        st.host_refused += 1;
                                    } else {
                                        let _ =
                                            t.decide_allow(&u, Some(true), true, true, false, now);
                                        h_dec = true;
                                        sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                                    }
                                }
                            }
                            3 => {
                                if let Some(u) = h_url.clone() {
                                    let p = alloc.alloc();
                                    if t.matches_host_load_cap(&u, now) {
                                        let _ =
                                            t.decide_allow(&u, Some(true), true, true, false, now);
                                        sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                                        if rng(&mut s).is_multiple_of(2) {
                                            let was_w0 = !h_ret;
                                            let pm = t.did_start_provisional(p);
                                            if pm && p != h_ptr {
                                                st.aba_match += 1;
                                            }
                                            if t.take_approved_document_for(p, &u, now)
                                                && h_non_comm
                                            {
                                                st.non_committed_steal += 1;
                                                if was_w0 {
                                                    st.window0 += 1;
                                                }
                                            }
                                        } else if t.take_approved_document_for(p, &u, now)
                                            && h_non_comm
                                        {
                                            st.scheme_before_prov += 1;
                                            st.non_committed_steal += 1;
                                        }
                                    } else if violate && h_prov {
                                        let bad = if rng(&mut s).is_multiple_of(2) { 0 } else { p };
                                        if t.take_approved_document_for(bad, &u, now) {
                                            if h_non_comm {
                                                st.non_committed_steal += 1;
                                            } else if bad == 0 {
                                                st.same_origin_unkeyed_null += 1;
                                            } else {
                                                st.same_origin_unkeyed_nonzero += 1;
                                            }
                                        }
                                    }
                                    alloc.release(p);
                                    sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                                }
                            }
                            4 => {
                                if h_ptr != 0 && h_ret && h_dec && !h_prov {
                                    if !t.did_start_provisional(h_ptr) {
                                        st.host_refused += 1;
                                    } else {
                                        h_prov = true;
                                    }
                                    sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                                }
                            }
                            5 => {
                                if let Some(u) = h_url.clone()
                                    && h_prov
                                {
                                    if violate {
                                        let bp = alloc.alloc();
                                        let bad =
                                            if rng(&mut s).is_multiple_of(2) { 0 } else { bp };
                                        if t.take_approved_document_for(bad, &u, now) {
                                            if h_non_comm {
                                                st.non_committed_steal += 1;
                                            } else if bad == 0 {
                                                st.same_origin_unkeyed_null += 1;
                                            } else {
                                                st.same_origin_unkeyed_nonzero += 1;
                                            }
                                        }
                                        alloc.release(bp);
                                    }
                                    if t.take_approved_document_for(h_ptr, &u, now) {
                                        sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                                        if t.take_approved_document_for(h_ptr, &u, now) {
                                            st.double_use += 1;
                                        }
                                    }
                                }
                            }
                            6 => {
                                let hop = hops[rng(&mut s) as usize % hops.len()];
                                let _ = t.decide_allow(hop, Some(true), false, false, false, now);
                                if h_live {
                                    alloc.release(h_ptr);
                                    h_live = false;
                                }
                                h_url = None;
                                h_ptr = 0;
                                h_dec = false;
                                h_prov = false;
                                h_ret = false;
                                if redir_live != 0 {
                                    alloc.release(redir_live);
                                }
                                redir_live = alloc.alloc();
                                t.did_server_redirect(redir_live, &out_url);
                                redir_in_flight = true;
                                sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                                let d = decide_navigation_in_chain(
                                    &NavRequest {
                                        url: &out_url,
                                        main_frame: true,
                                        from_host: false,
                                        download: false,
                                    },
                                    &gate,
                                    &ctx,
                                    t.is_chain_tainted(&a_url, false),
                                );
                                if d != NavDecision::Block(NavBlock::FileNotAllowed) {
                                    st.redir_escape_normal += 1;
                                } else {
                                    redirect_blocked += 1;
                                }
                            }
                            7 => {
                                t.did_fail(0xDEAD);
                                if h_live {
                                    alloc.release(h_ptr);
                                    h_live = false;
                                }
                                h_url = None;
                                h_ptr = 0;
                                h_dec = false;
                                h_prov = false;
                                h_ret = false;
                                sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                                if redir_in_flight {
                                    let d = decide_navigation_in_chain(
                                        &NavRequest {
                                            url: &out_url,
                                            main_frame: true,
                                            from_host: false,
                                            download: false,
                                        },
                                        &gate,
                                        &ctx,
                                        t.is_chain_tainted(&a_url, false),
                                    );
                                    if d != NavDecision::Block(NavBlock::FileNotAllowed) {
                                        st.redir_escape_overlap_other_fail += 1;
                                    }
                                    redir_in_flight = false;
                                }
                            }
                            8 => {
                                t.web_content_terminated();
                                if h_live {
                                    alloc.release(h_ptr);
                                    h_live = false;
                                }
                                h_url = None;
                                h_ptr = 0;
                                h_dec = false;
                                h_prov = false;
                                h_ret = false;
                                sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                                if redir_in_flight {
                                    let d = decide_navigation_in_chain(
                                        &NavRequest {
                                            url: &out_url,
                                            main_frame: true,
                                            from_host: false,
                                            download: false,
                                        },
                                        &gate,
                                        &ctx,
                                        t.is_chain_tainted(&a_url, false),
                                    );
                                    if d != NavDecision::Block(NavBlock::FileNotAllowed) {
                                        st.redir_escape_overlap_wct += 1;
                                    }
                                    redir_in_flight = false;
                                }
                            }
                            9 => {
                                t.did_commit(h_url.clone().unwrap_or_else(|| a_url.clone()));
                                if h_live {
                                    alloc.release(h_ptr);
                                    h_live = false;
                                }
                                if redir_live != 0 {
                                    alloc.release(redir_live);
                                    redir_live = 0;
                                }
                                h_url = None;
                                h_ptr = 0;
                                h_dec = false;
                                h_prov = false;
                                h_ret = false;
                                redir_in_flight = false;
                                sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                            }
                            _ => {
                                now += std::time::Duration::from_secs(
                                    [0, 4, 5, 10][rng(&mut s) as usize % 4],
                                );
                                let _ = t.expire_if_stale(now);
                                sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                            }
                        }
                    }
                    t.reset();
                    sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                    if h_live {
                        alloc.release(h_ptr);
                    }
                    if redir_live != 0 {
                        alloc.release(redir_live);
                    }
                    if !alloc.refs.is_empty() {
                        st.retain_leak += 1;
                    }
                    total_reused += alloc.reused;
                }
                println!(
                    "R11_REVIEW_FUZZ[{seed_name}/{alloc_name}/violate={violate}]: reused={total_reused} redirect_blocked={redirect_blocked} {st:?}"
                );
                // Note: host_refused is allowed (fail-closed) when a tainted redirect overlaps begin_host_load.
                let zero = Stats {
                    host_refused: st.host_refused,
                    ..Default::default()
                };
                assert_eq!(
                    st, zero,
                    "R11 review fuzz {seed_name}/{alloc_name}/violate={violate} escaped!"
                );
            }
        }
    }
}
