//! Re-pin query/fragment, approvals, and reload checks.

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
fn shared_fixture(name: &str) -> (Fx, PathBuf, PathBuf) {
    let fx = fixture(name);
    let home = fx.at("home");
    let hermes = fx.at("home/.hermes");
    for rel in [
        "home/report.html",
        "home/notes.txt",
        "home/docs/a.txt",
        "home/.hermes/cache/documents/mail.html",
        "home/.hermes/cache/documents/other-chat.pdf",
        "home/.hermes/profiles/work/cache/documents/mail.html",
        "home/.hermes/profiles/work/cache/documents/other.txt",
        "home/.hermes/cache/scratch/page.html",
        "home/.hermes/cache/scratch/other.txt",
        "home/.hermes/attachments/uploaded.html",
        "home/.hermes/attachments/other-chat.pdf",
        "home/.hermes/profiles/work/attachments/uploaded.html",
        "home/.hermes/profiles/work/attachments/other-chat.txt",
        "home/.hermes/uploads/web-page.html",
        "home/.hermes/uploads/web-other.txt",
        "home/.hermes/cache/images/page.html",
        "home/.hermes/cache/images/other.png",
        "elsewhere/work/attachments/uploaded.html",
        "elsewhere/work/attachments/other-chat.txt",
    ] {
        fx.write(rel);
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        fx.at("elsewhere/work"),
        fx.at("home/.hermes/profiles/linked"),
    )
    .unwrap();
    (fx, home, hermes)
}

/// A gate whose committed document is `file`, served through `hermes-preview:`.
#[cfg(unix)]
fn preview_gate(file: &Path, ctx: &FileScopeContext) -> (FileGate, String) {
    let mut gate = FileGate::default();
    let pin = file_pin_for(&file_url(file), ctx).expect("pin");
    let url = gate.preview_url(file, &pin).expect("scheme url");
    gate.did_navigate(&url, ctx);
    (gate, url)
}

/// The folder URL of a `hermes-preview:` document: origin, path secret and
/// the folder's absolute path, so `{base}/{rel}` names a file next to it.
#[cfg(unix)]
fn origin_of(url: &str) -> String {
    url.rsplit_once('/').unwrap().0.to_string()
}

// ---------------------------------------------------------------------------
// Round 4 follow-ups
// ---------------------------------------------------------------------------

/// Review follow-up 1: a re-pinning link keeps its `?query` and `#fragment`,
/// as Hermes Desktop keeps them on a `file:` navigation (Desktop's verdict ignores
/// both, Hermes Desktop (`preview-file-scope.ts:53-61`)). The query never names the
/// file and never carries or replaces the secret segment.
#[cfg(unix)]
#[test]
fn repin_keeps_query_and_fragment() {
    let (fx, home, hermes) = shared_fixture("repin-suffix");
    fx.write("home/a.html");
    fx.write("home/b.html");
    fx.write("work/A/index.html");
    fx.write("work/B/page.html");
    let mut ctx = fx.ctx();
    ctx.home_dir = Some(home.clone());
    ctx.set_sensitive_hermes_home(&hermes);
    let nav = |gate: &FileGate, url: &str| {
        decide_navigation(
            &NavRequest {
                url,
                main_frame: true,
                from_host: false,
                download: false,
            },
            gate,
            &ctx,
        )
    };

    // Shared folder: a.html -> b.html?id=3#part re-pins with the suffix.
    let (gate, a_url) = preview_gate(&fx.at("home/a.html"), &ctx);
    let o = origin_of(&a_url);
    let d = nav(&gate, &format!("{o}/b.html?id=3#part"));
    assert_eq!(
        d,
        NavDecision::LoadFile {
            path: fx.at("home/b.html"),
            read_access: fx.at("home/b.html"),
            suffix: "?id=3#part".into()
        },
        "shared folder a.html -> b.html"
    );
    // Same pin: kept (the page loads in place with its own URL).
    assert_eq!(
        nav(&gate, &format!("{o}/a.html?id=3#part")),
        NavDecision::Allow,
        "same pin"
    );

    // Sibling folder: A/index.html -> ../B/page.html#section.
    let (gate, a_url) = preview_gate(&fx.at("work/A/index.html"), &ctx);
    let o = origin_of(&a_url);
    let d = nav(&gate, &format!("{o}/../B/page.html#section"));
    assert_eq!(
        d,
        NavDecision::LoadFile {
            path: fx.at("work/B/page.html"),
            read_access: fx.at("work/B"),
            suffix: "#section".into()
        }
    );
    let mut gate_f = gate.clone();
    let pin_b = file_pin_for(&file_url(&fx.at("work/B/page.html")), &ctx).unwrap();
    assert!(
        gate_f
            .preview_url_with(&fx.at("work/B/page.html"), &pin_b, "#section")
            .unwrap()
            .ends_with("/work/B/page.html#section")
    );
    assert!(
        gate_f
            .preview_url_with(&fx.at("work/B/page.html"), &pin_b, "?id=3")
            .unwrap()
            .ends_with("/work/B/page.html?id=3")
    );

    // The new page URL carries the suffix after the secret and the path; the
    // file it names and the committed pin ignore the suffix.
    let NavDecision::LoadFile { path, suffix, .. } = nav(
        &gate,
        &format!("{o}/../B/page.html?q=1&r=%2F..%2F.env#frag"),
    ) else {
        panic!()
    };
    assert_eq!(suffix, "?q=1&r=%2F..%2F.env#frag");
    let mut gate2 = gate.clone();
    let pin = file_pin_for(&file_url(&path), &ctx).unwrap();
    let new_url = gate2.preview_url_with(&path, &pin, &suffix).unwrap();
    assert!(
        new_url.ends_with("/work/B/page.html?q=1&r=%2F..%2F.env#frag"),
        "{new_url}"
    );
    assert_eq!(
        gate2.file_url_for(&new_url),
        Some(file_url(&fx.at("work/B/page.html")))
    );
    assert_eq!(
        decide_navigation(
            &NavRequest {
                url: &new_url,
                main_frame: true,
                from_host: true,
                download: false
            },
            &gate2,
            &ctx
        ),
        NavDecision::Allow
    );
    gate2.did_navigate(&new_url, &ctx);
    assert_eq!(
        gate2.pin().map(|p| p.read_access().to_path_buf()),
        Some(fx.at("work/B"))
    );
    assert_eq!(
        gate2.display_url(&new_url),
        format!(
            "{}?q=1&r=%2F..%2F.env#frag",
            file_url(&fx.at("work/B/page.html"))
        )
    );
    // The handler gets the query (never the fragment) and serves the file.
    let served = preview_request_path(new_url.split('#').next().unwrap(), true, &gate2, &ctx);
    assert_eq!(served.as_deref(), Some(fx.at("work/B/page.html").as_path()));

    // A query cannot stand in for the secret: dropping the secret segment and
    // putting it in the query names nothing.
    let t = preview_token(&new_url).unwrap().to_string();
    let secret = gate2.origin(&t).unwrap().secret.clone();
    let abs = url::Url::from_file_path(fx.at("work/B/page.html"))
        .unwrap()
        .path()
        .to_string();
    for forged in [
        format!("hermes-preview://{t}{abs}?{secret}"),
        format!("hermes-preview://{t}/?/{secret}{abs}"),
        format!("hermes-preview://{t}/x{abs}?s={secret}"),
    ] {
        assert_eq!(gate2.file_url_for(&forged), None, "{forged}");
        assert_eq!(
            preview_request_path(&forged, false, &gate2, &ctx),
            None,
            "{forged}"
        );
    }
    // A suffix that is not a bare query/fragment is dropped.
    assert!(
        gate2
            .preview_url_with(&path, &pin, "/../../etc/passwd")
            .unwrap()
            .ends_with("/work/B/page.html")
    );
    assert_eq!(url_suffix("hermes-preview://t/s/a.html"), "");
    assert_eq!(url_suffix("file:///a.html?x#y"), "?x#y");

    // A raw file: link keeps its suffix too.
    let raw = format!("{}?id=3#part", file_url(&fx.at("work/B/page.html")));
    assert!(
        matches!(nav(&gate, &raw), NavDecision::LoadFile { suffix, .. } if suffix == "?id=3#part")
    );
}

/// Review follow-up 2: a same-document fragment navigation leaves a pending
/// approval for another load alone, and a navigation with no target frame
/// (`_blank`, `window.open`, denied as a window,
/// Hermes Desktop (`window-open-policy.ts:46-58`)) never records one.
#[test]
fn approvals_survive_fragment_navigations_and_skip_new_window_requests() {
    let b = "hermes-preview://tb/sb/b/page.html";
    let a = "hermes-preview://ta/sa/a/index.html";
    let mut ap = DocumentApproval::default();
    // Host load of B approved, then the page (still A) sets location.hash.
    ap.approve(b, a);
    ap.approve(&format!("{a}#part"), a);
    assert_eq!(
        ap.pending(),
        Some(b),
        "a fragment navigation keeps B's approval"
    );
    assert!(ap.take(b), "B's document request is judged main_frame=true");
    // Control: no fragment navigation.
    ap.approve(b, a);
    assert!(ap.take(b));
    // A fragment navigation with nothing pending records nothing.
    ap.approve(&format!("{a}#x"), a);
    assert_eq!(ap.pending(), None);

    // `_blank` / window.open: no target frame -> no approval.
    assert!(!records_document_approval(b, None), "nil targetFrame");
    assert!(!records_document_approval(b, Some(false)), "subframe");
    assert!(records_document_approval(b, Some(true)), "main frame");
    assert!(!records_document_approval(
        "https://example.com/",
        Some(true)
    ));
    assert!(!records_document_approval(
        "hermes-preview://t:80/s/a.html",
        Some(true)
    ));
    assert!(same_url_without_fragment(&format!("{b}#x"), b));
    assert!(!same_url_without_fragment(a, b));

    // Compared strictly against `committed` (never provisional `webView.URL`,
    // which WKWebView sets to `target` before `decidePolicyForNavigationAction`,
    // `r8diag1` TRACE lines 225-226, 241-242, 257-258).
    ap.approve_against(b, a, false);
    ap.approve_against(&format!("{a}#race"), a, false);
    assert_eq!(
        ap.pending(),
        Some(b),
        "fragment nav against committed URL keeps B's approval"
    );
    // A cross-document re-pin with `#fragment` approves even though provisional
    // `webView.URL` would already equal `b#part`.
    let b_frag = format!("{b}?id=3#part");
    ap.clear();
    ap.approve_against(&b_frag, a, false);
    assert_eq!(
        ap.pending(),
        Some(format!("{b}?id=3").as_str()),
        "cross-doc #fragment load must approve"
    );
    assert!(
        ap.take(&b_frag),
        "scheme handler receives #fragment and matches stripped approval"
    );
    // First load on a brand-new view (empty `committed`) with `#fragment` approves.
    ap.approve_against(&b_frag, "", false);
    assert_eq!(ap.pending(), Some(format!("{b}?id=3").as_str()));
    ap.clear();
    // Reload of the committed page with `#fragment` approves.
    let a_frag = format!("{a}#top");
    ap.approve_against(&a_frag, &a_frag, false);
    assert_eq!(
        ap.pending(),
        None,
        "non-reload same-doc fragment skips approval"
    );
    ap.approve_against(&a_frag, &a_frag, true);
    assert_eq!(
        ap.pending(),
        Some(a),
        "reload with #fragment approves document request"
    );
    // A non-fragment nav still replaces the approval.
    let c = "hermes-preview://tc/sc/c/page.html";
    ap.approve_against(c, a, false);
    assert_eq!(ap.pending(), Some(c));

    // `fragment_conflicts_with_host_load` truth table (R4-2).
    assert!(fragment_conflicts_with_host_load(
        a,
        &format!("{a}#race"),
        Some(true),
        false,
        true
    ));
    assert!(fragment_conflicts_with_host_load(
        &format!("{a}#part"),
        &format!("{a}#race"),
        Some(true),
        false,
        true
    ));
    assert!(
        !fragment_conflicts_with_host_load(a, &format!("{a}#race"), Some(true), false, false),
        "no host load"
    );
    assert!(
        !fragment_conflicts_with_host_load(a, &format!("{a}#race"), Some(true), true, true),
        "host-initiated"
    );
    assert!(
        !fragment_conflicts_with_host_load(a, &format!("{a}#race"), Some(false), false, true),
        "subframe"
    );
    assert!(
        !fragment_conflicts_with_host_load(a, &format!("{a}#race"), None, false, true),
        "nil targetFrame"
    );
    assert!(
        !fragment_conflicts_with_host_load(a, b, Some(true), false, true),
        "non-fragment navigation"
    );
    assert!(
        !fragment_conflicts_with_host_load("", &format!("{a}#race"), Some(true), false, true),
        "nothing committed"
    );
}

/// Round 5 (R4-1): `HostLoads` matches pending host loads ignoring only
/// `#fragment` (WebKit may drop the fragment from `WKNavigationAction.request.URL`),
/// while still requiring exact token, secret, path, and query.
#[test]
fn host_loads_ignore_fragment_only() {
    let mut loads = HostLoads::default();
    let full = "hermes-preview://t/s/work/sub/page.html?id=3#part";
    loads.push(full.to_string());
    assert!(
        !loads.take("hermes-preview://t/s/work/sub/page.html"),
        "query mismatch refused"
    );
    assert!(
        !loads.take("hermes-preview://t/s/work/sub/page.html?id=4"),
        "query value mismatch refused"
    );
    assert!(
        !loads.take("hermes-preview://t/x/work/sub/page.html?id=3"),
        "secret mismatch refused"
    );
    assert!(
        !loads.take("hermes-preview://u/s/work/sub/page.html?id=3"),
        "token mismatch refused"
    );
    assert!(
        !loads.take("hermes-preview://t/s/work/other/page.html?id=3"),
        "path mismatch refused"
    );
    assert_eq!(loads.len(), 1);
    assert!(
        loads.take("hermes-preview://t/s/work/sub/page.html?id=3"),
        "fragment dropped matches"
    );
    assert!(loads.is_empty());
    assert!(
        !loads.take("hermes-preview://t/s/work/sub/page.html?id=3"),
        "consumed once"
    );
    // Fragment-only suffix matches with or without fragment.
    loads.push("hermes-preview://t/s/work/B/page.html#section".to_string());
    assert!(loads.take("hermes-preview://t/s/work/B/page.html"));
    loads.push("hermes-preview://t/s/work/B/page.html?q=1&r=%2F..%2F.env#frag".to_string());
    assert!(loads.take("hermes-preview://t/s/work/B/page.html?q=1&r=%2F..%2F.env"));
    // Round 7: bounded to the single latest host URL, and `clear()` empties it.
    loads.push("hermes-preview://t/s/work/A/old.html".to_string());
    loads.push("hermes-preview://t/s/work/B/new.html".to_string());
    assert_eq!(loads.len(), 1);
    assert!(
        !loads.take("hermes-preview://t/s/work/A/old.html"),
        "older cancelled host load dropped"
    );
    assert_eq!(loads.len(), 1);
    loads.clear();
    assert!(loads.is_empty());
    assert!(!loads.take("hermes-preview://t/s/work/B/new.html"));
}

/// Round 7 (decision 2): `is_reload` approves ONLY the committed document
/// (same URL ignoring `#fragment`), never a different document or when
/// nothing is committed.
#[test]
fn approve_against_reload_only_approves_committed_document() {
    let a = "hermes-preview://ta/sa/a/index.html";
    let b = "hermes-preview://tb/sb/b/page.html";
    let mut ap = DocumentApproval::default();
    ap.approve_against(b, a, true);
    assert_eq!(
        ap.pending(),
        None,
        "reload of B while A committed must not approve B"
    );
    ap.approve_against(b, "", true);
    assert_eq!(
        ap.pending(),
        None,
        "reload with empty committed must not approve B"
    );
    ap.approve_against(a, "", true);
    assert_eq!(
        ap.pending(),
        None,
        "reload with empty committed must not approve A"
    );
    ap.approve_against("", "", true);
    assert_eq!(
        ap.pending(),
        None,
        "reload with empty committed and empty target must not approve"
    );
    // Existing pending approval is left untouched on a mismatched reload.
    ap.approve_against(a, a, true);
    assert_eq!(ap.pending(), Some(a), "reload of committed A approves A");
    ap.approve_against(b, a, true);
    assert_eq!(
        ap.pending(),
        Some(a),
        "mismatched reload must not replace pending A with B"
    );
    // Fragment variations of committed A approve A (fragment stripped).
    ap.clear();
    ap.approve_against(&format!("{a}#x"), a, true);
    assert_eq!(
        ap.pending(),
        Some(a),
        "reload of A#x while A committed approves A"
    );
    ap.clear();
    ap.approve_against(&format!("{a}#x"), &format!("{a}#y"), true);
    assert_eq!(
        ap.pending(),
        Some(a),
        "reload of A#x while A#y committed approves A"
    );
}

/// Round 7 (decision 3): every reset, cancel, supersession, terminal, crash,
/// and 5 s silent-drop path clears `host_nav_in_flight`, `host_nav_ptr`,
/// `host_nav_started_at`, `host_loads`, and `approval`, so no stale host load
/// can ever be consumed and page `#fragment` navigations always work after.
#[test]
fn host_nav_liveness_matrix_all_paths_clear_state() {
    let a = "hermes-preview://ta/sa/site/index.html";
    let a2 = "hermes-preview://ta/sa/site/page2.html";
    let b = "hermes-preview://tb/sb/other/page.html";
    let t0 = std::time::Instant::now();
    let assert_idle = |t: &HostNavTracker, label: &str| {
        assert!(!t.host_nav_in_flight, "{label}: host_nav_in_flight stuck");
        assert_eq!(t.host_nav_ptr, 0, "{label}: host_nav_ptr stuck");
        assert!(
            t.host_nav_started_at.is_none(),
            "{label}: host_nav_started_at stuck"
        );
        assert!(t.host_loads.is_empty(), "{label}: host_loads stuck");
        assert_eq!(t.approval.pending(), None, "{label}: approval stuck");
    };
    let setup = |with_decide: bool| -> HostNavTracker {
        let mut t = HostNavTracker::default();
        t.did_commit(a.to_string());
        t.begin_host_load(b.to_string(), t0);
        t.finish_load_request(0x100);
        if with_decide {
            let consumed = t.take_host_load(b, t0);
            assert!(consumed);
            assert!(t.decide_allow(b, Some(true), true, consumed, false, t0));
            assert_eq!(t.approval.pending(), Some(b));
        }
        // While host load is active (<5s), a conflicting page #fragment nav is cancelled.
        assert!(!t.decide_allow(&format!("{a}#race"), Some(true), false, false, false, t0));
        t
    };

    // 1. null loadRequest: result
    let mut t = HostNavTracker::default();
    t.did_commit(a.to_string());
    t.begin_host_load(b.to_string(), t0);
    t.finish_load_request(0);
    assert_idle(&t, "null_load_request");
    assert!(t.decide_allow(&format!("{a}#ok"), Some(true), false, false, false, t0));

    // 2. stop() -> reset()
    let mut t = setup(false);
    t.reset();
    assert_idle(&t, "stop");
    assert!(!t.take_host_load(b, t0));
    assert!(t.decide_allow(&format!("{a}#ok"), Some(true), false, false, false, t0));

    // 3. load_url() -> reset()
    let mut t = setup(true);
    t.reset();
    assert_idle(&t, "load_url");
    assert!(t.decide_allow(&format!("{a}#ok"), Some(true), false, false, false, t0));

    // 4. load_html() -> reset()
    let mut t = setup(true);
    t.reset();
    assert_idle(&t, "load_html");
    assert!(t.decide_allow(&format!("{a}#ok"), Some(true), false, false, false, t0));

    // 5. harness_load_html_at() -> reset()
    let mut t = setup(true);
    t.reset();
    assert_idle(&t, "harness_load_html_at");
    assert!(t.decide_allow(&format!("{a}#ok"), Some(true), false, false, false, t0));

    // 6. go_back() -> reset()
    let mut t = setup(true);
    t.reset();
    assert_idle(&t, "go_back");
    assert!(t.decide_allow(&format!("{a}#ok"), Some(true), false, false, false, t0));

    // 7. go_forward() -> reset()
    let mut t = setup(true);
    t.reset();
    assert_idle(&t, "go_forward");
    assert!(t.decide_allow(&format!("{a}#ok"), Some(true), false, false, false, t0));

    // 8. reload() -> reset()
    let mut t = setup(true);
    t.reset();
    assert_idle(&t, "reload");
    assert!(t.decide_allow(&format!("{a}#ok"), Some(true), false, false, false, t0));

    // 9. new load_preview() replaces old host load (leaves only new URL)
    let c = "hermes-preview://tc/sc/third/page.html";
    let mut t = setup(false);
    t.begin_host_load(c.to_string(), t0);
    assert_eq!(t.host_loads.len(), 1);
    assert!(!t.take_host_load(b, t0), "old URL cannot be consumed");
    assert!(t.take_host_load(c, t0), "only new URL remains");

    // 10-13. superseding page non-fragment main-frame navigations: https, about, data, blob
    for (label, url) in [
        ("supersede_https", "https://example.com/"),
        ("supersede_about", "about:blank"),
        ("supersede_data", "data:text/html,hi"),
        ("supersede_blob", "blob:https://example.com/id"),
    ] {
        for with_decide in [false, true] {
            let mut t = setup(with_decide);
            assert!(
                t.decide_allow(url, Some(true), false, false, false, t0),
                "{label}"
            );
            assert_idle(&t, &format!("{label}_dec{with_decide}"));
            assert!(
                t.decide_allow(&format!("{a}#ok"), Some(true), false, false, false, t0),
                "{label}"
            );
        }
    }

    // 14. superseding page same-pin hermes-preview: navigation
    let mut t = setup(true);
    assert!(t.decide_allow(a2, Some(true), false, false, false, t0));
    assert!(!t.host_nav_in_flight);
    assert_eq!(t.host_nav_ptr, 0);
    assert!(t.host_loads.is_empty());
    assert_eq!(t.approval.pending(), Some(a2));

    // 15. did_commit matching nav_ptr
    let mut t = setup(true);
    t.did_commit(b.to_string());
    assert_idle(&t, "did_commit_match");
    assert!(t.decide_allow(&format!("{b}#ok"), Some(true), false, false, false, t0));

    // 16. did_commit mismatched nav_ptr / superseding https commit
    let mut t = setup(false);
    t.did_commit("https://other.example/".to_string());
    assert_idle(&t, "did_commit_mismatch");
    assert!(t.decide_allow(
        "https://other.example/#ok",
        Some(true),
        false,
        false,
        false,
        t0
    ));

    // 17. did_fail matching nav_ptr
    let mut t = setup(true);
    t.did_fail(0x100);
    assert_idle(&t, "did_fail_match");
    assert!(t.decide_allow(&format!("{a}#ok"), Some(true), false, false, false, t0));

    // 18. did_fail mismatched nav_ptr preserves active host load (B1 / A15)
    let mut t = setup(false);
    t.did_fail(0x999);
    assert_eq!(
        t.host_nav_ptr, 0x100,
        "mismatched did_fail must not disturb active host load"
    );
    assert!(t.host_nav_in_flight);
    t.did_fail(0x100);
    assert_idle(&t, "did_fail_after_match");
    assert!(t.decide_allow(&format!("{a}#ok"), Some(true), false, false, false, t0));

    // 19. did_finish matching, null, and post-expiry nav_ptr (kills M11).
    for (label, ptr, at) in [
        ("did_finish_match", 0x100usize, t0),
        ("did_finish_null", 0usize, t0),
        ("did_finish_after_expiry", 0x100usize, t0 + HOST_NAV_TIMEOUT),
    ] {
        let mut t = setup(true);
        t.did_finish(ptr, at);
        assert_idle(&t, label);
        assert!(t.decide_allow(&format!("{a}#ok"), Some(true), false, false, false, at));
    }

    // 20. webViewWebContentProcessDidTerminate:
    let mut t = setup(true);
    t.web_content_terminated();
    assert_idle(&t, "web_content_terminated");
    assert!(t.decide_allow(&format!("{a}#ok"), Some(true), false, false, false, t0));

    // 21. silent WebKit drop with zero callbacks (5 s guard releases ONLY
    // host_nav_in_flight and host_nav_started_at so fragment navs never wedge;
    // host_loads and approval stay intact for a legitimate late callback).
    let mut t = setup(false);
    assert!(t.is_host_load_in_flight(t0 + std::time::Duration::from_secs(4)));
    assert!(!t.decide_allow(
        &format!("{a}#early"),
        Some(true),
        false,
        false,
        false,
        t0 + std::time::Duration::from_secs(4)
    ));
    assert!(!t.is_host_load_in_flight(t0 + HOST_NAV_TIMEOUT));
    assert!(!t.host_nav_in_flight);
    assert!(t.host_nav_started_at.is_none());
    assert_eq!(
        t.host_loads.len(),
        1,
        "late host decidePolicy still matches after expiry"
    );
    assert!(
        !t.take_host_load(a, t0 + HOST_NAV_TIMEOUT),
        "non-matching URL still refused after expiry"
    );
    assert!(t.decide_allow(
        &format!("{a}#ok"),
        Some(true),
        false,
        false,
        false,
        t0 + HOST_NAV_TIMEOUT
    ));

    let mut t = setup(true);
    assert!(t.is_host_load_in_flight(t0 + std::time::Duration::from_secs(4)));
    assert!(!t.decide_allow(
        &format!("{a}#early"),
        Some(true),
        false,
        false,
        false,
        t0 + std::time::Duration::from_secs(4)
    ));
    assert!(!t.is_host_load_in_flight(t0 + HOST_NAV_TIMEOUT));
    assert!(!t.host_nav_in_flight);
    assert!(t.host_nav_started_at.is_none());
    assert_eq!(
        t.approval.pending(),
        Some(b),
        "late scheme task approval survives expiry"
    );
    assert!(t.decide_allow(
        &format!("{a}#ok"),
        Some(true),
        false,
        false,
        false,
        t0 + HOST_NAV_TIMEOUT
    ));
    assert!(
        t.did_start_provisional(0x100),
        "matching provisional confirms late host load"
    );
    assert!(t.take_approved_document(b, t0 + std::time::Duration::from_secs(30)));

    // 22. decide_non_allow on a host load (Block / Download)
    let mut t = setup(false);
    t.decide_non_allow(true);
    assert_idle(&t, "decide_non_allow_host");
    assert!(t.decide_allow(&format!("{a}#ok"), Some(true), false, false, false, t0));

    // 23. mismatched reload clears stale in-flight state and never approves target
    let mut t = setup(false);
    assert!(t.decide_allow(b, Some(true), true, false, true, t0));
    assert_idle(&t, "mismatched_reload");
    assert!(t.decide_allow(&format!("{a}#ok"), Some(true), false, false, false, t0));
}
