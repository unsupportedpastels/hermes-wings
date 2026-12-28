use std::cell::RefCell;
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::*;

pub(super) struct TempDir(PathBuf);

impl Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) type RecordingFixture = (
    RecordingWebView,
    Rc<RefCell<Vec<BrowserEvent>>>,
    Rc<RefCell<Vec<String>>>,
);

pub(super) fn recording(download_to: Option<PathBuf>) -> RecordingFixture {
    let log = Rc::new(RefCell::new(Vec::new()));
    let opened = Rc::new(RefCell::new(Vec::new()));
    let host = BrowserHost::recording(log.clone(), opened.clone(), download_to);
    (
        RecordingWebView::new(&WebViewConfig::default(), host),
        log,
        opened,
    )
}

#[test]
fn recording_web_view_tracks_back_and_forward() {
    let (mut wv, _, _) = recording(None);
    wv.load_url("http://127.0.0.1:5173/").unwrap();
    wv.load_url("http://127.0.0.1:5173/b").unwrap();
    assert!(wv.nav_state().can_go_back);
    wv.go_back();
    assert_eq!(wv.nav_state().url, "http://127.0.0.1:5173/");
    assert!(wv.nav_state().can_go_forward);
    wv.go_forward();
    assert_eq!(wv.nav_state().url, "http://127.0.0.1:5173/b");
    wv.go_back();
    wv.load_url("http://127.0.0.1:5173/c").unwrap();
    assert!(
        !wv.nav_state().can_go_forward,
        "a new load drops the forward list"
    );
    assert_eq!(
        wv.calls(),
        vec![
            "load_url http://127.0.0.1:5173/",
            "load_url http://127.0.0.1:5173/b",
            "go_back",
            "go_forward",
            "go_back",
            "load_url http://127.0.0.1:5173/c",
        ]
    );
    assert_eq!(
        wv.load_url("mailto:a@b.c"),
        Err(LoadRefused::UnsupportedScheme)
    );
    assert_eq!(
        wv.load_url("file:///etc/hosts"),
        Err(LoadRefused::UnsupportedScheme),
        "files go through load_file"
    );
    assert_eq!(
        wv.load_url("javascript:alert(1)"),
        Err(LoadRefused::UnsupportedScheme)
    );
    wv.load_url("http://0.0.0.0:8080/x").unwrap();
    assert_eq!(
        wv.nav_state().url,
        "http://127.0.0.1:8080/x",
        "bind address rewritten like Desktop"
    );
    wv.load_url("about:blank").unwrap();
    assert_eq!(wv.nav_state().url, "about:blank");
}

#[test]
fn recording_web_view_reports_title_loading_and_progress() {
    let (mut wv, log, _) = recording(None);
    wv.load_url("https://example.com/").unwrap();
    wv.simulate_progress("", true, 0.4);
    let st = wv.nav_state();
    assert!(st.loading);
    assert_eq!(st.progress, 0.4);
    wv.simulate_progress("Example", false, 1.0);
    assert_eq!(wv.nav_state().title, "Example");
    assert!(!wv.nav_state().loading);
    assert!(
        log.borrow()
            .iter()
            .filter(|e| **e == BrowserEvent::NavStateChanged)
            .count()
            >= 3
    );
}

#[test]
fn mock_pins_local_files_and_blocks_reads_outside_the_folder() {
    let dir = std::env::temp_dir().join(format!("wings-browser-mock-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let mut dir = TempDir(dir);
    fs::create_dir_all(dir.join("site")).unwrap();
    fs::write(dir.join("site/index.html"), "x").unwrap();
    fs::write(dir.join("site/app.js"), "x").unwrap();
    fs::write(dir.join("secret.txt"), "x").unwrap();
    fs::write(dir.join("site/.env"), "K=1").unwrap();
    dir.0 = fs::canonicalize(&*dir).unwrap();
    let (mut wv, log, _) = recording(None);
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    let pin = wv.file_pin().expect("pinned");
    assert_eq!(pin.root, dir.join("site"));
    let url = |p: &str| url::Url::from_file_path(dir.join(p)).unwrap().to_string();
    // Frames load through the pin's own `hermes-preview:` origin.
    let origin = wv.committed_url().rsplit_once('/').unwrap().0.to_string();
    assert_eq!(
        wv.simulate_page_navigation(&format!("{origin}/app.js"), false, false),
        NavDecision::Allow
    );
    assert_eq!(
        wv.simulate_page_navigation(&format!("{origin}/../secret.txt"), false, false),
        NavDecision::Block(policy::NavBlock::FileNotAllowed),
        "`..` cannot climb above the origin's folder"
    );
    // A raw file: URL in a frame is refused, inside the folder or not.
    assert_eq!(
        wv.simulate_page_navigation(&url("site/app.js"), false, false),
        NavDecision::Block(policy::NavBlock::FileNotAllowed)
    );
    assert_eq!(
        wv.simulate_page_navigation(&url("secret.txt"), false, false),
        NavDecision::Block(policy::NavBlock::FileNotAllowed)
    );
    assert_eq!(
        wv.load_file(dir.join("site/.env").to_str().unwrap()),
        Err(LoadRefused::FileNotAllowed)
    );
    assert_eq!(
        wv.simulate_page_navigation("mailto:me@example.com", true, false),
        NavDecision::Block(policy::NavBlock::ExternalProtocol)
    );
    assert!(log.borrow().contains(&BrowserEvent::NavigationBlocked {
        url: url("secret.txt"),
        reason: policy::NavBlock::FileNotAllowed,
        kind: policy::NavBlockKind::Subframe,
    }));
    // Back to a non-file page drops the pin; forward to the file restores it.
    wv.load_url("https://example.com/").unwrap();
    assert_eq!(wv.file_pin(), None);
    wv.go_back();
    assert_eq!(wv.file_pin().map(|p| p.root), Some(dir.join("site")));
}

/// Port of Desktop `installPreviewFileScope wiring` (desktop main-process preview-file-scope.test.ts):
/// every preview-family partition is gated, including a named profile's sibling jar.
#[test]
fn every_profile_web_view_is_gated() {
    let dir = std::env::temp_dir().join(format!("wings-browser-gated-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let mut dir = TempDir(dir);
    fs::create_dir_all(dir.join("site")).unwrap();
    fs::write(dir.join("site/index.html"), "x").unwrap();
    fs::write(dir.join("outside.txt"), "x").unwrap();
    dir.0 = fs::canonicalize(&*dir).unwrap();
    for profile in [None, Some("work".to_string())] {
        let host = BrowserHost::recording(Rc::default(), Rc::default(), None);
        let mut wv = RecordingWebView::new(
            &WebViewConfig {
                profile: profile.clone(),
            },
            host,
        );
        assert!(policy::is_preview_partition(Some(&wv.partition())));
        wv.load_file(dir.join("site/index.html").to_str().unwrap())
            .unwrap();
        let outside = url::Url::from_file_path(dir.join("outside.txt"))
            .unwrap()
            .to_string();
        assert_eq!(
            wv.simulate_page_navigation(&outside, false, false),
            NavDecision::Block(policy::NavBlock::FileNotAllowed),
            "{profile:?}"
        );
    }
}

#[test]
fn mock_denies_popups_and_hands_trusted_blank_clicks_to_the_os_browser() {
    let (wv, log, opened) = recording(None);
    assert!(!wv.simulate_popup("https://ads.example/?id=1"));
    assert_eq!(
        wv.simulate_blank_link_click("https://docs.example/", false, 0),
        None
    );
    assert_eq!(
        wv.simulate_blank_link_click("file:///etc/hosts", true, 0),
        None
    );
    assert_eq!(
        wv.simulate_blank_link_click("https://docs.example/", true, 0)
            .as_deref(),
        Some("https://docs.example/")
    );
    assert_eq!(*opened.borrow(), vec!["https://docs.example/".to_string()]);
    assert_eq!(
        log.borrow()[0],
        BrowserEvent::PopupDenied {
            origin: "https://ads.example".into()
        }
    );
}

#[test]
fn mock_answers_permissions_and_downloads_like_desktop() {
    let target = std::env::temp_dir().join("wings-browser-mock-download.txt");
    let (wv, log, _) = recording(Some(target.clone()));
    assert!(wv.simulate_permission("fullscreen"));
    assert!(!wv.simulate_permission("media"));
    assert!(!wv.simulate_permission("geolocation"));
    assert_eq!(
        wv.simulate_download("notes.txt", "text/plain"),
        Some(target.clone())
    );
    let (cancel, cancel_log, _) = recording(None);
    assert_eq!(cancel.simulate_download("notes.txt", "text/plain"), None);
    assert!(cancel_log.borrow().contains(&BrowserEvent::DownloadFailed {
        reason: "cancelled".into()
    }));
    assert!(log.borrow().contains(&BrowserEvent::Permission {
        permission: "media".into(),
        allowed: false
    }));
    assert!(
        log.borrow()
            .contains(&BrowserEvent::DownloadFinished { path: target })
    );
}

#[test]
fn each_profile_rides_its_own_partition() {
    let host = || BrowserHost::recording(Rc::default(), Rc::default(), None);
    let default = RecordingWebView::new(&WebViewConfig::default(), host());
    let work = RecordingWebView::new(
        &WebViewConfig {
            profile: Some("work".into()),
        },
        host(),
    );
    assert_eq!(default.partition(), "persist:hermes-preview");
    assert_eq!(work.partition(), "persist:hermes-preview-work");
}

pub(super) fn site(name: &str) -> TempDir {
    let dir = std::env::temp_dir().join(format!("wings-browser-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let mut dir = TempDir(dir);
    for rel in [
        "site/index.html",
        "site/app.js",
        "site/style.css",
        "site/logo.png",
        "site/.env",
        "site/id_rsa",
        "site/sub/page.html",
        "other/page.html",
    ] {
        let p = dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, format!("content of {rel}")).unwrap();
    }
    dir.0 = fs::canonicalize(&*dir).unwrap();
    dir
}

/// D1: a local file is served through `hermes-preview://<token>/`, the
/// chrome shows Desktop's `file:///` URL, and each pin has its own token.

#[test]
fn mock_serves_local_files_through_a_per_pin_scheme_origin() {
    let dir = site("scheme");
    let (mut wv, _, _) = recording(None);
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    let raw = wv.committed_url();
    assert!(
        raw.starts_with("hermes-preview://") && raw.ends_with("/index.html"),
        "{raw}"
    );
    let file_url = url::Url::from_file_path(dir.join("site/index.html"))
        .unwrap()
        .to_string();
    assert_eq!(
        wv.nav_state().url,
        file_url,
        "the address bar shows the file URL"
    );
    let site_token = policy::preview_token(&raw).unwrap().to_string();
    // The page's folder URL: origin, path secret, absolute folder path.
    let site_base = raw.rsplit_once('/').unwrap().0.to_string();
    // A page link into a subfolder re-pins under a new token.
    let sub = format!("{site_base}/sub/page.html");
    let decision = wv.simulate_page_navigation(&sub, true, false);
    assert!(
        matches!(decision, NavDecision::LoadFile { .. }),
        "{decision:?}"
    );
    let sub_raw = wv.committed_url();
    let sub_token = policy::preview_token(&sub_raw).unwrap().to_string();
    assert_ne!(sub_token, site_token, "each pin gets its own origin");
    assert_eq!(wv.file_pin().unwrap().root, dir.join("site/sub"));
    // The earlier pin's origin serves nothing to the new document.
    assert_eq!(
        wv.simulate_preview_request(&format!("{site_base}/app.js"), false, None),
        None
    );
    // Back restores the first document and its own origin.
    wv.go_back();
    assert_eq!(
        policy::preview_token(&wv.committed_url()),
        Some(site_token.as_str())
    );
    assert!(
        wv.simulate_preview_request(&format!("{site_base}/app.js"), false, None)
            .is_some()
    );
    // The origin alone (what an embedded frame learns) names nothing: the
    // path secret is required (review N2).
    assert_eq!(
        wv.simulate_preview_request(
            &format!("hermes-preview://{site_token}/app.js"),
            false,
            None
        ),
        None
    );
    // A raw file: link inside the pin goes to the scheme URL.
    let raw_inside = url::Url::from_file_path(dir.join("site/style.css"))
        .unwrap()
        .to_string();
    assert!(matches!(
        wv.simulate_page_navigation(&raw_inside, true, false),
        NavDecision::LoadFile { .. }
    ));
    assert!(wv.committed_url().starts_with("hermes-preview://"));
    wv.go_back();
    // Outside the pin too: Desktop opens any non-sensitive file as the
    // top-level page (Hermes Desktop (`preview-file-scope.ts:32-34`)), re-pinned.
    let raw_outside = url::Url::from_file_path(dir.join("other/page.html"))
        .unwrap()
        .to_string();
    assert!(matches!(
        wv.simulate_page_navigation(&raw_outside, true, false),
        NavDecision::LoadFile { .. }
    ));
    assert_eq!(wv.file_pin().unwrap().root, dir.join("other"));
    // A sensitive one never.
    wv.go_back();
    let raw_env = url::Url::from_file_path(dir.join("site/.env"))
        .unwrap()
        .to_string();
    assert_eq!(
        wv.simulate_page_navigation(&raw_env, true, false),
        NavDecision::Block(policy::NavBlock::FileNotAllowed)
    );
}

/// Review follow-up 1 (round 4): a re-pinning link keeps its `?query` and
/// `#fragment` in the new page URL and the address bar, as Desktop's
/// Hermes Desktop guest does for a `file:` navigation; the file and pin ignore them.
#[test]
fn mock_repin_keeps_query_and_fragment() {
    let dir = site("suffix");
    let (mut wv, log, _) = recording(None);
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    let site_base = wv.committed_url().rsplit_once('/').unwrap().0.to_string();
    let file_url = url::Url::from_file_path(dir.join("site/sub/page.html"))
        .unwrap()
        .to_string();
    // Query only.
    let sub_qo = format!("{site_base}/sub/page.html?id=3");
    assert!(
        matches!(wv.simulate_page_navigation(&sub_qo, true, false), NavDecision::LoadFile { suffix, .. } if suffix == "?id=3")
    );
    assert!(wv.committed_url().ends_with("/sub/page.html?id=3"));
    assert_eq!(wv.nav_state().url, format!("{file_url}?id=3"));
    // Query + fragment.
    wv.go_back();
    let sub = format!("{site_base}/sub/page.html?id=3#part");
    let decision = wv.simulate_page_navigation(&sub, true, false);
    assert!(
        matches!(&decision, NavDecision::LoadFile { suffix, .. } if suffix == "?id=3#part"),
        "{decision:?}"
    );
    let committed = wv.committed_url();
    assert!(
        committed.starts_with("hermes-preview://")
            && committed.ends_with("/sub/page.html?id=3#part"),
        "{committed}"
    );
    assert_eq!(wv.file_pin().unwrap().root, dir.join("site/sub"));
    assert_eq!(wv.nav_state().url, format!("{file_url}?id=3#part"));
    // The handler sees the query (never the fragment) and serves the page.
    let request = committed.split('#').next().unwrap().to_string();
    assert!(wv.simulate_preview_request(&request, true, None).is_some());
    // Cross-folder (sibling) link with only a fragment.
    wv.go_back();
    let other = format!("{site_base}/../other/page.html#section");
    assert!(
        matches!(wv.simulate_page_navigation(&other, true, false), NavDecision::LoadFile { suffix, .. } if suffix == "#section")
    );
    assert!(wv.committed_url().ends_with("/other/page.html#section"));
    assert_eq!(wv.file_pin().unwrap().root, dir.join("other"));
    // Traversal-like query text + fragment.
    wv.go_back();
    let trav = format!("{site_base}/sub/page.html?q=1&r=%2F..%2F.env#frag");
    assert!(
        matches!(wv.simulate_page_navigation(&trav, true, false), NavDecision::LoadFile { suffix, .. } if suffix == "?q=1&r=%2F..%2F.env#frag")
    );
    assert!(
        wv.committed_url()
            .ends_with("/sub/page.html?q=1&r=%2F..%2F.env#frag")
    );
    assert!(
        !log.borrow()
            .iter()
            .any(|e| matches!(e, BrowserEvent::NavigationBlocked { .. }))
    );
}

/// Round 5 (R4-2): when WebKit reports the provisional host target as
/// `webView.URL` during a concurrent fragment navigation on the still-
/// committed page, the host load's document approval must survive.
#[test]
fn mock_host_load_survives_fragment_navigation_with_provisional_url() {
    let dir = site("frag-race");
    let (mut wv, _, _) = recording(None);
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    let site_page = wv.committed_url();
    // Without a host load in flight, a fragment nav commits and leaves no approval.
    assert_eq!(
        wv.simulate_page_navigation(&format!("{site_page}#part"), true, false),
        NavDecision::Allow
    );
    assert!(wv.committed_url().ends_with("/site/index.html#part"));
    assert!(!wv.inner.lock().unwrap().nav.approval.pending().is_some());
    // With a host load in flight, the conflicting fragment nav is suppressed
    // so WKWebView does not silently abort the pending loadRequest:.
    let pending = wv
        .begin_host_file_load(&dir.join("other/page.html"), "")
        .unwrap();
    assert_eq!(
        wv.simulate_page_navigation(&format!("{site_page}#race"), true, false),
        NavDecision::Allow
    );
    assert!(
        wv.committed_url().ends_with("/site/index.html#part"),
        "conflicting fragment did not commit"
    );
    assert_eq!(wv.finish_host_file_load(&pending), Ok(()));
    assert!(wv.committed_url().ends_with("/other/page.html"));
    assert_eq!(wv.file_pin().unwrap().root, dir.join("other"));
}

/// Round 6 (R4-1): a brand-new web view loading a file with `#fragment`
/// commits even when `webView.URL` already equals the provisional target.
#[test]
fn mock_first_load_with_fragment_commits() {
    let dir = site("first-frag");
    let (wv, _, _) = recording(None);
    assert_eq!(
        wv.commit_file(&dir.join("site/index.html"), "?id=3#part"),
        Ok(())
    );
    assert!(wv.committed_url().ends_with("/site/index.html?id=3#part"));
    assert_eq!(wv.file_pin().unwrap().root, dir.join("site"));
}

/// Review INFO (round 3): a refused `hermes-preview:` navigation reaches
/// the host's events with neither the origin token nor the path secret.
#[test]
fn mock_blocked_preview_navigations_carry_no_token() {
    let dir = site("redact");
    let (mut wv, log, _) = recording(None);
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    let raw = wv.committed_url();
    let token = policy::preview_token(&raw).unwrap().to_string();
    let guess = format!("hermes-preview://{token}/app.js");
    assert_eq!(
        wv.simulate_page_navigation(&guess, true, false),
        NavDecision::Block(policy::NavBlock::FileNotAllowed)
    );
    let blocked: Vec<_> = log
        .borrow()
        .iter()
        .filter(|e| matches!(e, BrowserEvent::NavigationBlocked { .. }))
        .cloned()
        .collect();
    assert_eq!(
        blocked,
        vec![BrowserEvent::NavigationBlocked {
            url: policy::REDACTED_PREVIEW_URL.into(),
            reason: policy::NavBlock::FileNotAllowed,
            kind: policy::NavBlockKind::NavigationDenied,
        }]
    );
    assert!(
        log.borrow()
            .iter()
            .all(|e| !format!("{e:?}").contains(&token))
    );
}

/// D1 / F5: every request is judged; sensitive names inside the pinned
/// folder are refused for every resource type (Desktop:
/// Hermes Desktop (`preview-file-scope.ts:28`), test "refuses sensitive names and
/// missing files inside the folder").
#[test]
fn mock_scheme_requests_refuse_sensitive_names_for_every_resource_type() {
    let dir = site("subres");
    let (mut wv, _, _) = recording(None);
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    let origin = wv.committed_url().rsplit_once('/').unwrap().0.to_string();
    // script, img, css and fetch all arrive as the same scheme request.
    for (kind, name) in [
        ("script", "app.js"),
        ("img", "logo.png"),
        ("css", "style.css"),
        ("fetch", "sub/page.html"),
    ] {
        let served = wv.simulate_preview_request(&format!("{origin}/{name}"), false, None);
        assert_eq!(
            served.map(|s| s.body),
            Some(format!("content of site/{name}").into_bytes()),
            "{kind}"
        );
    }
    for kind in ["script", "img", "css", "fetch"] {
        for name in [
            ".env",
            "id_rsa",
            "missing.js",
            "../other/page.html",
            "%2e%2e/other/page.html",
            "sub%2fpage.html",
        ] {
            assert_eq!(
                wv.simulate_preview_request(&format!("{origin}/{name}"), false, None),
                None,
                "{kind} {name}"
            );
        }
    }
    // A credential-looking alias is refused by its requested name even when
    // it resolves to an innocent file (Desktop `realLocalPath`, `:53-61`).
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("site/sub"), dir.join("site/.ssh")).unwrap();
        assert!(
            wv.simulate_preview_request(&format!("{origin}/sub/page.html"), false, None)
                .is_some()
        );
        for kind in ["script", "img", "css", "fetch"] {
            assert_eq!(
                wv.simulate_preview_request(&format!("{origin}/.ssh/page.html"), false, None),
                None,
                "{kind}"
            );
        }
    }
    // ...and as documents (main-frame requests).
    for name in [".env", "id_rsa"] {
        assert_eq!(
            wv.simulate_preview_request(&format!("{origin}/{name}"), true, None),
            None,
            "document {name}"
        );
    }
}

/// F2: a download is honored only for a URL the rules allow.
#[test]
fn mock_download_never_bypasses_the_file_gate() {
    let dir = site("dl");
    let (mut wv, log, _) = recording(Some(dir.join("saved.bin")));
    wv.load_file(dir.join("site/index.html").to_str().unwrap())
        .unwrap();
    let origin = wv.committed_url().rsplit_once('/').unwrap().0.to_string();
    let env = url::Url::from_file_path(dir.join("site/.env"))
        .unwrap()
        .to_string();
    for url in [
        env.as_str(),
        &format!("{origin}/.env"),
        "file:///home/nobody/.ssh/id_rsa",
        "example-app://open",
    ] {
        let d = wv.simulate_page_navigation(url, true, true);
        assert!(matches!(d, NavDecision::Block(_)), "{url}: {d:?}");
    }
    assert!(
        !log.borrow()
            .iter()
            .any(|e| matches!(e, BrowserEvent::DownloadStarted { .. }))
    );
    assert_eq!(
        wv.simulate_page_navigation(&format!("{origin}/app.js"), true, true),
        NavDecision::Download
    );
    assert_eq!(
        wv.simulate_page_navigation("https://example.com/r.pdf", true, true),
        NavDecision::Download
    );
}

/// D2 item 3: the inspector starts off; `set_inspectable` is recorded.
#[test]
fn mock_inspector_defaults_off_and_records_the_toggle() {
    let (mut wv, _, _) = recording(None);
    assert!(!wv.inspectable());
    wv.set_inspectable(true);
    assert!(wv.inspectable());
    wv.set_inspectable(false);
    assert_eq!(
        wv.calls(),
        vec!["set_inspectable true", "set_inspectable false"]
    );
    const { assert!(!policy::INSPECTABLE_BY_DEFAULT) };
}

/// D3: untrusted HTML never gets a base URL (so no site's origin).
#[test]
fn mock_load_html_has_no_base_origin() {
    let (mut wv, _, _) = recording(None);
    wv.load_url("https://bank.example/").unwrap();
    wv.load_html("<h1>x</h1>");
    assert_eq!(wv.calls().last().unwrap(), "load_html 10 bytes");
    assert_eq!(wv.nav_state().url, "about:blank");
    assert_eq!(wv.file_pin(), None);
}

#[test]
fn scripts_return_queued_results() {
    let (mut wv, _, _) = recording(None);
    wv.push_script_result(Ok("\"hello\"".into()));
    let got = Rc::new(RefCell::new(None));
    let g = got.clone();
    wv.evaluate_script(
        "document.title",
        Box::new(move |r| *g.borrow_mut() = Some(r)),
    );
    assert_eq!(*got.borrow(), Some(Ok("\"hello\"".to_string())));
}

#[test]
fn portal_init_options_bridge_event_and_host_api_round_trip() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let opened = Rc::new(RefCell::new(Vec::new()));
    let host_cb = BrowserHost::recording(log.clone(), opened, None);
    let opts = WebViewInitOptions::portal("window.__wingsBoot = 1;");
    let wv = RecordingWebView::with_options(&WebViewConfig::default(), &opts, host_cb);

    assert_eq!(wv.partition(), crate::bridge::PORTAL_PARTITION);
    assert_eq!(wv.user_scripts(), vec!["window.__wingsBoot = 1;"]);
    assert_eq!(
        wv.bridge_handlers(),
        vec![
            crate::bridge::PORTAL_BRIDGE_HANDLER,
            crate::embed::PORTAL_EMBED_BRIDGE_HANDLER,
        ]
    );
    assert_eq!(wv.init_options(), opts);

    let req_payload = serde_json::json!({
        "v": crate::bridge::BRIDGE_VERSION,
        "kind": "req",
        "id": "wreq-7",
        "type": "guest.api",
        "payload": {
            "id": "wreq-7",
            "request": { "method": "GET", "path": "/api/health?detail=1" }
        }
    })
    .to_string();
    wv.emit_bridge_message(crate::bridge::PORTAL_BRIDGE_HANDLER, &req_payload);
    assert!(log.borrow().contains(&BrowserEvent::BridgeMessage {
        handler: crate::bridge::PORTAL_BRIDGE_HANDLER.into(),
        payload: req_payload.clone(),
    }));

    let upstream = crate::embed::RecordingUpstream::new().with_default_api_response(
        crate::embed::UpstreamResponse::json(200, br#"{"ok":true}"#.to_vec()),
    );
    let mut host = crate::WebViewHost::new();
    host.ensure_surface_with(crate::SecondarySurface::Settings, || {
        Ok((Box::new(wv.clone()), None))
    })
    .unwrap();

    let parsed = host
        .dispatch_bridge_message(&req_payload, &upstream)
        .expect("parsed api request");
    assert!(matches!(
        parsed,
        crate::bridge::PortalBridgeFromWeb::ApiRequest { ref id, .. } if id == "wreq-7"
    ));

    let calls = upstream.calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        crate::embed::RecordedUpstreamCall::ApiRequest(r) => {
            assert_eq!(r.method, "GET");
            assert_eq!(r.path, "/api/health");
            assert_eq!(r.query.as_deref(), Some("detail=1"));
        }
        other => panic!("unexpected upstream call: {other:?}"),
    }

    let expected_script =
        crate::bridge::encode_host_message_script(&crate::bridge::PortalBridgeToWeb::ApiResponse {
            id: "wreq-7".into(),
            ok: true,
            body: Some(serde_json::json!({ "ok": true })),
            error: None,
        })
        .unwrap();
    assert!(
        wv.calls()
            .iter()
            .any(|c| c == &format!("evaluate_script {expected_script}"))
    );

    // NavigateToChat is returned to the caller for native handling.
    let nav_payload = serde_json::json!({
        "type": "guest.navigateToChatSession",
        "payload": { "sessionId": "sess-42" }
    })
    .to_string();
    let nav = host
        .dispatch_bridge_message(&nav_payload, &upstream)
        .expect("parsed navigate");
    assert!(matches!(
        nav,
        crate::bridge::PortalBridgeFromWeb::NavigateToChat {
            session_id: Some(ref sid),
            ..
        } if sid == "sess-42"
    ));

    // Malformed payloads return None without panicking.
    assert!(host.dispatch_bridge_message("{bad", &upstream).is_none());
}
