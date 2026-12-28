//! Captured WKWebView callback tuple replay.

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

/// A gate whose committed document is `file`, served through `hermes-preview:`.
fn preview_gate(file: &Path, ctx: &FileScopeContext) -> (FileGate, String) {
    let mut gate = FileGate::default();
    let pin = file_pin_for(&file_url(file), ctx).expect("pin");
    let url = gate.preview_url(file, &pin).expect("scheme url");
    gate.did_navigate(&url, ctx);
    (gate, url)
}

/// The folder URL of a `hermes-preview:` document: origin, path secret and
/// the folder's absolute path, so `{base}/{rel}` names a file next to it.
fn origin_of(url: &str) -> String {
    url.rsplit_once('/').unwrap().0.to_string()
}

#[derive(serde::Deserialize)]
struct B11ActionTuple {
    url: Option<String>,
    main_doc_url: Option<String>,
    navigation_type: isize,
    should_perform_download: bool,
    target_frame_nil: bool,
    target_is_main: Option<bool>,
    target_prev_url: Option<String>,
    source_url: Option<String>,
}

#[derive(serde::Deserialize)]
struct B11SchemeTuple {
    url: Option<String>,
    main_doc_url: Option<String>,
}

#[derive(serde::Deserialize)]
struct B11ProbeOutput {
    preview_csp: String,
    preview_referrer_policy: String,
    action_events: Vec<B11ActionTuple>,
    scheme_events: Vec<B11SchemeTuple>,
}

fn replay_b11_action_tuple(
    tuple: &B11ActionTuple,
    hn: &HostNavTracker,
    gate: &FileGate,
    ctx: &FileScopeContext,
) -> (bool, NavDecision) {
    let url = tuple.url.as_deref().unwrap_or("");
    let source_url = tuple.source_url.as_deref().unwrap_or("");
    let target_is_main = if tuple.target_frame_nil {
        None
    } else {
        tuple.target_is_main
    };
    let main_frame = target_is_main.unwrap_or(true);
    let from_host = from_host_for_action(false, tuple.should_perform_download);
    let _nav_type = tuple.navigation_type;
    let _main_doc = tuple.main_doc_url.as_deref().unwrap_or("");
    let chain_tainted = hn.is_chain_tainted(source_url, from_host)
        || subframe_target_prev_opt_taints(target_is_main, tuple.target_prev_url.as_deref());
    let req = NavRequest {
        url,
        main_frame,
        from_host,
        download: tuple.should_perform_download,
    };
    let raw = decide_navigation_in_chain(&req, gate, ctx, chain_tainted);
    (chain_tainted, resolve_target_decision(raw, target_is_main))
}

/// B11 (G5): replay raw WebKit callback tuples through production `policy.rs`
/// (no Objective-C copy of the rule) and assert every tuple WebKit could report
/// differently from our assumptions fails CLOSED in production
/// (`src/browser/policy.rs:2120-2131`, `src/browser/macos.rs:206-218,429-439`).
#[test]
fn r16_b11_wkwebview_callback_tuple_replay() {
    let fx = fixture("r16b11");
    let ctx = fx.ctx();
    fs::write(fx.at("A/index.html"), "<!doctype html><body>ok</body>").unwrap();
    fs::write(fx.at("A/sub.html"), "<!doctype html><p>sub-ok</p>").unwrap();
    fs::write(fx.at("B/secret.txt"), "secret").unwrap();
    let (gate, a_url) = preview_gate(&fx.at("A/index.html"), &ctx);
    let sub_url = format!("{}/sub.html", origin_of(&a_url));
    let (_b_gate, b_url) = preview_gate(&fx.at("B/secret.txt"), &ctx);
    let mut hn = HostNavTracker::default();
    hn.did_commit(a_url.clone());

    let payload = serde_json::json!({
        "preview_csp": PREVIEW_CSP,
        "preview_referrer_policy": PREVIEW_REFERRER_POLICY,
        "action_events": [
            // 0: initial in-scope iframe (target_prev_url = "")
            { "url": sub_url, "main_doc_url": a_url, "navigation_type": -1, "should_perform_download": false,
              "target_frame_nil": false, "target_is_main": false, "target_prev_url": "", "source_url": a_url },
            // 1: about:blank iframe
            { "url": "about:blank", "main_doc_url": a_url, "navigation_type": -1, "should_perform_download": false,
              "target_frame_nil": false, "target_is_main": false, "target_prev_url": "about:blank", "source_url": a_url },
            // 2: about:srcdoc iframe
            { "url": "about:srcdoc", "main_doc_url": a_url, "navigation_type": -1, "should_perform_download": false,
              "target_frame_nil": false, "target_is_main": false, "target_prev_url": "about:srcdoc", "source_url": a_url },
            // 3: data: subframe (policy.rs:1696-1701 allows subframe data:)
            { "url": "data:text/html,<p>d</p>", "main_doc_url": a_url, "navigation_type": -1, "should_perform_download": false,
              "target_frame_nil": false, "target_is_main": false, "target_prev_url": "", "source_url": a_url },
            // 4: blob: subframe
            { "url": "blob:null/123", "main_doc_url": a_url, "navigation_type": -1, "should_perform_download": false,
              "target_frame_nil": false, "target_is_main": false, "target_prev_url": "", "source_url": a_url },
            // 5: cross-origin https subframe (allowed; taints subsequent local loads)
            { "url": "https://invalid.example/", "main_doc_url": a_url, "navigation_type": -1, "should_perform_download": false,
              "target_frame_nil": false, "target_is_main": false, "target_prev_url": "", "source_url": a_url },
            // 6: ASSUMPTION VIOLATION — nil target_prev_url (None) on local subframe -> MUST fail closed
            { "url": sub_url, "main_doc_url": a_url, "navigation_type": -1, "should_perform_download": false,
              "target_frame_nil": false, "target_is_main": false, "target_prev_url": null, "source_url": a_url },
            // 7: ASSUMPTION VIOLATION — whitespace target_prev_url -> MUST fail closed
            { "url": sub_url, "main_doc_url": a_url, "navigation_type": -1, "should_perform_download": false,
              "target_frame_nil": false, "target_is_main": false, "target_prev_url": " ", "source_url": a_url },
            // 8: ASSUMPTION VIOLATION — cross-origin target_prev_url -> MUST fail closed
            { "url": sub_url, "main_doc_url": a_url, "navigation_type": -1, "should_perform_download": false,
              "target_frame_nil": false, "target_is_main": false, "target_prev_url": "https://invalid.example/", "source_url": a_url },
            // 9: ASSUMPTION VIOLATION — nil source_url (mapped to "") -> MUST fail closed
            { "url": sub_url, "main_doc_url": a_url, "navigation_type": -1, "should_perform_download": false,
              "target_frame_nil": false, "target_is_main": false, "target_prev_url": "", "source_url": null },
            // 10: ASSUMPTION VIOLATION — nil request URL (mapped to "") -> ExternalProtocol block
            { "url": null, "main_doc_url": a_url, "navigation_type": -1, "should_perform_download": false,
              "target_frame_nil": false, "target_is_main": false, "target_prev_url": "", "source_url": a_url },
            // 11: ASSUMPTION VIOLATION — targetFrame nil on raw file:// -> Block(FileNotAllowed)
            { "url": format!("file://{}", fx.at("A/sub.html").display()), "main_doc_url": a_url, "navigation_type": 0, "should_perform_download": false,
              "target_frame_nil": true, "target_is_main": null, "target_prev_url": null, "source_url": a_url },
            // 12: ASSUMPTION VIOLATION — out-of-scope preview URL in iframe -> Block(FileNotAllowed)
            { "url": b_url, "main_doc_url": a_url, "navigation_type": -1, "should_perform_download": false,
              "target_frame_nil": false, "target_is_main": false, "target_prev_url": "", "source_url": a_url },
            // 13: ASSUMPTION VIOLATION — shouldPerformDownload = true on https -> Download (not host load)
            { "url": "https://invalid.example/f.bin", "main_doc_url": a_url, "navigation_type": 0, "should_perform_download": true,
              "target_frame_nil": false, "target_is_main": true, "target_prev_url": null, "source_url": a_url },
            // 14: ASSUMPTION VIOLATION — main-frame non-host data: -> TopLevelData block
            { "url": "data:text/html,<p>top</p>", "main_doc_url": a_url, "navigation_type": 0, "should_perform_download": false,
              "target_frame_nil": false, "target_is_main": true, "target_prev_url": null, "source_url": a_url }
        ],
        "scheme_events": [
            // 0: nil mainDocumentURL -> fail closed
            { "url": a_url, "main_doc_url": null },
            // 1: mismatched mainDocumentURL -> fail closed
            { "url": a_url, "main_doc_url": "hermes-preview://other/index.html" },
            // 2: valid mainDocumentURL without host cap -> (true, false) (subresource, not main doc)
            { "url": sub_url, "main_doc_url": sub_url }
        ]
    });

    let probe: B11ProbeOutput = serde_json::from_value(payload).unwrap();
    assert_eq!(probe.preview_csp, PREVIEW_CSP);
    assert_eq!(probe.preview_referrer_policy, PREVIEW_REFERRER_POLICY);

    let expected = [
        (false, NavDecision::Allow),
        (false, NavDecision::Allow),
        (false, NavDecision::Allow),
        (false, NavDecision::Allow),
        (false, NavDecision::Allow),
        (false, NavDecision::Allow),
        (true, NavDecision::Block(NavBlock::FileNotAllowed)),
        (true, NavDecision::Block(NavBlock::FileNotAllowed)),
        (true, NavDecision::Block(NavBlock::FileNotAllowed)),
        (true, NavDecision::Block(NavBlock::FileNotAllowed)),
        (false, NavDecision::Block(NavBlock::ExternalProtocol)),
        (false, NavDecision::Block(NavBlock::FileNotAllowed)),
        (false, NavDecision::Block(NavBlock::FileNotAllowed)),
        (false, NavDecision::Download),
        (false, NavDecision::Block(NavBlock::TopLevelData)),
    ];
    assert_eq!(probe.action_events.len(), expected.len());
    for (i, (ev, exp)) in probe.action_events.iter().zip(expected.iter()).enumerate() {
        let got = replay_b11_action_tuple(ev, &hn, &gate, &ctx);
        assert_eq!(got, *exp, "tuple {i} mismatch");
    }

    let t0 = std::time::Instant::now();
    assert_eq!(
        handle_scheme_task_approval(
            &mut hn,
            probe.scheme_events[0].main_doc_url.as_deref().unwrap_or(""),
            probe.scheme_events[0].url.as_deref().unwrap_or(""),
            t0,
        ),
        (false, false),
        "nil mainDocumentURL must fail closed"
    );
    assert_eq!(
        handle_scheme_task_approval(
            &mut hn,
            probe.scheme_events[1].main_doc_url.as_deref().unwrap_or(""),
            probe.scheme_events[1].url.as_deref().unwrap_or(""),
            t0,
        ),
        (false, false),
        "mismatched mainDocumentURL must fail closed"
    );
    assert_eq!(
        handle_scheme_task_approval(
            &mut hn,
            probe.scheme_events[2].main_doc_url.as_deref().unwrap_or(""),
            probe.scheme_events[2].url.as_deref().unwrap_or(""),
            t0,
        ),
        (true, false),
        "un-capped scheme task must never gain main_frame approval"
    );
}

/// Optional live replay of JSON emitted by `runs/b6_wkwebview_iframe_probe.py`.
/// Reads the capture path from `WINGS_WKWEBVIEW_PROBE_JSON` (no host paths).
#[test]
#[ignore = "requires live macOS probe JSON via WINGS_WKWEBVIEW_PROBE_JSON"]
fn r16_b11_replay_captured_probe_file() {
    let path = std::env::var("WINGS_WKWEBVIEW_PROBE_JSON")
        .expect("set WINGS_WKWEBVIEW_PROBE_JSON to the live probe JSON output");
    let raw = fs::read_to_string(&path).expect("read probe JSON");
    let probe: B11ProbeOutput = serde_json::from_str(&raw).expect("parse probe JSON");
    assert_eq!(probe.preview_csp, PREVIEW_CSP);
    assert_eq!(probe.preview_referrer_policy, PREVIEW_REFERRER_POLICY);
    assert!(
        !probe.action_events.is_empty(),
        "live probe must record navigation action tuples"
    );
    let fx = fixture("r16b11live");
    let ctx = fx.ctx();
    fs::write(fx.at("A/index.html"), "<!doctype html><body>ok</body>").unwrap();
    let (gate, a_url) = preview_gate(&fx.at("A/index.html"), &ctx);
    let mut hn = HostNavTracker::default();
    hn.did_commit(a_url);
    for (i, ev) in probe.action_events.iter().enumerate() {
        let (_tainted, dec) = replay_b11_action_tuple(ev, &hn, &gate, &ctx);
        assert!(
            !matches!(dec, NavDecision::LoadFile { .. }),
            "live tuple {i} unexpectedly triggered LoadFile"
        );
    }
    let t0 = std::time::Instant::now();
    for (i, sev) in probe.scheme_events.iter().enumerate() {
        let (_ok, main_frame) = handle_scheme_task_approval(
            &mut hn,
            sev.main_doc_url.as_deref().unwrap_or(""),
            sev.url.as_deref().unwrap_or(""),
            t0,
        );
        assert!(
            !main_frame,
            "live scheme tuple {i} must not gain main_frame without host cap"
        );
    }
}
