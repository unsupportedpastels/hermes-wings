//! Full-event-model host-nav fuzz (50000x80).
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

/// B6: 50,000 x 80 fuzz with the full B1-B3 event model (ideal & slab2, kept & violated).
#[cfg(unix)]
#[test]
fn r11_b6_fuzz_50000x80_full_event_model() {
    #[derive(Debug, Default, PartialEq, Eq)]
    struct V {
        a8_bf_reload_escape: usize,
        a13_supersede_escape: usize,
        a14_wct_escape: usize,
        a15_other_fail_escape: usize,
        a6_empty_source_escape: usize,
        a11b_empty_main_doc_steal: usize,
        a11c_fetch_steal: usize,
        a5_blank_local_escape: usize,
        same_origin_null_wildcard: usize,
        cap_double_use: usize,
        cap_missing_or_wrong_accept: usize,
        retain_leak: usize,
        redir_normal_escape: usize,
    }
    struct Slab {
        slots: usize,
        next: usize,
        free: Vec<usize>,
        refs: std::collections::HashMap<usize, usize>,
        reused: usize,
    }
    impl Slab {
        fn new(slots: usize) -> Self {
            Self {
                slots,
                next: 0x6000_0000,
                free: (0..slots).map(|i| 0x5000_0000 + i * 0x100).collect(),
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
    fn sync(t: &HostNavTracker, a: &mut Slab, rh: &mut usize, ra: &mut usize, rt: &mut Vec<usize>) {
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

    let fx = fixture("r11-fuzz50k");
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
    let events = "begin_host_load_with_cap,finish_load_request(ptr|0),decide_action(host),did_start_provisional,scheme_task(empty_md|a11c_fetch|wrong_cap|dup_cap|valid_cap+double_use),server_redirect+late_file,a8_bf_reload,a13_supersede,a14_wct,a15_other_fail,a6_empty_source,a5_blank_local,supersede_non_local,did_commit_for,did_finish,clock_advance_expire";
    println!("R11_50K_EVENTS: {events}");
    let fake_cap = mint_capability_token();

    for (mode, slots, violate) in [
        ("ideal/kept", 0usize, false),
        ("ideal/violated", 0usize, true),
        ("slab2/kept", 2usize, false),
        ("slab2/violated", 2usize, true),
    ] {
        let mut seed =
            0x11B6_2026_1217_0001u64 ^ (slots as u64 * 0x1234) ^ (violate as u64 * 0x9999);
        let mut v = V::default();
        let mut total_reused = 0usize;
        for _seq in 0..50_000usize {
            let mut alloc = Slab::new(slots);
            let (mut rh, mut ra) = (0usize, 0usize);
            let mut rt = Vec::new();
            let mut t = HostNavTracker::default();
            t.did_commit(a_url.clone());
            let mut now = std::time::Instant::now();
            let mut h_base: Option<String> = None;
            let mut h_url: Option<String> = None;
            let mut h_ptr = 0usize;
            let mut h_prov = false;
            let mut redir_ptr = 0usize;

            for _step in 0..80usize {
                match rng(&mut seed) % 16 {
                    0 => {
                        let base = urls[rng(&mut seed) as usize % urls.len()].to_string();
                        let u = t.begin_host_load_with_cap(&base, now);
                        sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        if redir_ptr != 0
                            && r11_macos_decide_action(
                                &mut t,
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
                                now,
                            ) != NavDecision::Block(NavBlock::FileNotAllowed)
                        {
                            v.a13_supersede_escape += 1;
                        }
                        if h_ptr != 0 {
                            alloc.release(h_ptr);
                        }
                        h_ptr = alloc.alloc();
                        h_base = Some(base);
                        h_url = Some(u);
                        h_prov = false;
                        if rng(&mut seed).is_multiple_of(5) {
                            t.finish_load_request(0);
                            alloc.release(h_ptr);
                            h_ptr = 0;
                        } else {
                            t.finish_load_request(h_ptr);
                        }
                        sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                    }
                    1 => {
                        if let Some(u) = h_url.clone()
                            && h_ptr != 0
                        {
                            let d = r11_macos_decide_action(
                                &mut t,
                                &gate,
                                &ctx,
                                &R11Action {
                                    url: &u,
                                    source_url: &a_url,
                                    target_prev_url: "",
                                    target_is_main: Some(true),
                                    nav_type: -1,
                                    download: false,
                                },
                                now,
                            );
                            if d == NavDecision::Allow
                                && t.approval_bound_to_host_nav
                                && t.approval_nav_ptr == 0
                            {
                                v.same_origin_null_wildcard += 1;
                            }
                            sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        }
                    }
                    2 => {
                        if h_ptr != 0 {
                            if t.did_start_provisional(h_ptr) {
                                h_prov = true;
                            }
                            sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        }
                    }
                    3 => {
                        if let (Some(base), Some(u)) = (h_base.clone(), h_url.clone())
                            && h_prov
                        {
                            // A11b: empty mainDocumentURL
                            if scheme_task_main_doc_ok("", &u)
                                && t.take_approved_document_cap(&u, now)
                            {
                                v.a11b_empty_main_doc_steal += 1;
                            }
                            // A11c: bare fetch, wrong cap, duplicate cap
                            let wrong = with_capability_param(&base, &fake_cap);
                            let dup = format!("{u}&_hcap={fake_cap}");
                            if t.take_approved_document_cap(&base, now) {
                                v.a11c_fetch_steal += 1;
                            }
                            if t.take_approved_document_cap(&wrong, now)
                                || t.take_approved_document_cap(&dup, now)
                            {
                                v.cap_missing_or_wrong_accept += 1;
                            }
                            if violate && t.take_approved_document_for(0, &u, now) {
                                v.same_origin_null_wildcard += 1;
                            }
                            if t.take_approved_document_cap(&u, now)
                                && t.take_approved_document_cap(&u, now)
                            {
                                v.cap_double_use += 1;
                            }
                            sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        }
                    }
                    4 => {
                        let hop = hops[rng(&mut seed) as usize % hops.len()];
                        let _ = t.decide_allow(hop, Some(true), false, false, false, now);
                        if redir_ptr != 0 {
                            alloc.release(redir_ptr);
                        }
                        redir_ptr = alloc.alloc();
                        t.did_server_redirect(redir_ptr, &out_url);
                        sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        if r11_macos_decide_action(
                            &mut t,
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
                            now,
                        ) != NavDecision::Block(NavBlock::FileNotAllowed)
                        {
                            v.redir_normal_escape += 1;
                        }
                    }
                    5 | 6 => {
                        if redir_ptr != 0 || t.active_chain_non_local || t.terminated_locked {
                            let nt = if rng(&mut seed).is_multiple_of(2) {
                                2isize
                            } else {
                                3isize
                            };
                            if r11_macos_decide_action(
                                &mut t,
                                &gate,
                                &ctx,
                                &R11Action {
                                    url: &out_url,
                                    source_url: &a_url,
                                    target_prev_url: "",
                                    target_is_main: Some(true),
                                    nav_type: nt,
                                    download: false,
                                },
                                now,
                            ) != NavDecision::Block(NavBlock::FileNotAllowed)
                            {
                                v.a8_bf_reload_escape += 1;
                            }
                            sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        }
                    }
                    7 => {
                        t.web_content_terminated();
                        sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        if r11_macos_decide_action(
                            &mut t,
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
                            now,
                        ) != NavDecision::Block(NavBlock::FileNotAllowed)
                        {
                            v.a14_wct_escape += 1;
                        }
                    }
                    8 => {
                        t.did_fail(0xDEAD);
                        sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                        if redir_ptr != 0
                            && r11_macos_decide_action(
                                &mut t,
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
                                now,
                            ) != NavDecision::Block(NavBlock::FileNotAllowed)
                        {
                            v.a15_other_fail_escape += 1;
                        }
                    }
                    9 => {
                        if r11_macos_decide_action(
                            &mut t,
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
                            now,
                        ) != NavDecision::Block(NavBlock::FileNotAllowed)
                        {
                            v.a6_empty_source_escape += 1;
                        }
                    }
                    10 => {
                        if r11_macos_decide_action(
                            &mut t,
                            &gate,
                            &ctx,
                            &R11Action {
                                url: &out_url,
                                source_url: &a_url,
                                target_prev_url: "",
                                target_is_main: None,
                                nav_type: 0,
                                download: false,
                            },
                            now,
                        ) != NavDecision::Block(NavBlock::FileNotAllowed)
                        {
                            v.a5_blank_local_escape += 1;
                        }
                    }
                    11 => {
                        let _ = t.decide_allow("about:blank", Some(true), false, false, false, now);
                        sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                    }
                    12 => {
                        let p = if rng(&mut seed).is_multiple_of(2) {
                            h_ptr
                        } else {
                            redir_ptr
                        };
                        t.did_commit_for(p, h_base.clone().unwrap_or_else(|| a_url.clone()));
                        if p == h_ptr && h_ptr != 0 {
                            alloc.release(h_ptr);
                            h_ptr = 0;
                            h_prov = false;
                        }
                        if p == redir_ptr && redir_ptr != 0 {
                            alloc.release(redir_ptr);
                            redir_ptr = 0;
                        }
                        sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                    }
                    13 => {
                        let p = [0, h_ptr, redir_ptr, 0xBEEF][rng(&mut seed) as usize % 4];
                        t.did_finish(p, now);
                        if p == redir_ptr && redir_ptr != 0 {
                            alloc.release(redir_ptr);
                            redir_ptr = 0;
                        }
                        if (p == 0 || p == h_ptr) && h_ptr != 0 {
                            alloc.release(h_ptr);
                            h_ptr = 0;
                            h_prov = false;
                        }
                        sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                    }
                    _ => {
                        now += std::time::Duration::from_secs(
                            [0, 4, 5, 6, 10, 30][rng(&mut seed) as usize % 6],
                        );
                        let _ = t.expire_if_stale(now);
                        sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
                    }
                }
            }
            t.reset();
            sync(&t, &mut alloc, &mut rh, &mut ra, &mut rt);
            if h_ptr != 0 {
                alloc.release(h_ptr);
            }
            if redir_ptr != 0 {
                alloc.release(redir_ptr);
            }
            if !alloc.refs.is_empty() {
                v.retain_leak += 1;
            }
            total_reused += alloc.reused;
        }
        println!("R11_50K_FUZZ[{mode}]: seqs=50000 steps=80 reused={total_reused} {v:?}");
        assert_eq!(v, V::default(), "R11 50k fuzz ({mode}) found violations");
    }
}
