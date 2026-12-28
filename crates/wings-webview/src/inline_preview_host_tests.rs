use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde_json::json;

use super::{
    InlinePreviewError, InlinePreviewEvent, InlinePreviewHost, InlinePreviewScope,
    InlineWidgetMount,
};
use crate::bridge::PORTAL_PARTITION;
use crate::events::{
    INLINE_PREVIEW_BRIDGE_HANDLER, INLINE_PREVIEW_PARTITION, LoadRefused, MAX_INLINE_BRIDGE_BYTES,
    WebViewConfig, WebViewInitOptions, is_inline_preview_blank_url,
    is_inline_preview_security_origin, is_inline_preview_source_url,
};
use crate::inline_preview_shell::{
    EmbedFrameSpec, EmbedResizeOrigin, INLINE_PREVIEW_DEFAULT_HEIGHT, INLINE_PREVIEW_MAX_HEIGHT,
    INLINE_PREVIEW_MIN_HEIGHT, INLINE_PREVIEW_RESIZE_TOLERANCE, INTENT_THROTTLE_MS,
    InlinePreviewTheme, IntentAck, MAX_INTENT_LENGTH, MAX_JS_SAFE_INT, build_embed_shell_html,
    build_inline_preview_shell_html, frame_size_from_message, theme_prelude,
    validate_embed_iframe_url,
};
use crate::policy::FilePin;
use crate::preview_host::DropProbe;
use crate::windows::{WebMessageRoute, route_web_message};
use crate::{BrowserHost, NavState, RecordingWebView, WebViewBackend, WebViewError};

#[path = "inline_preview_shell_tests.rs"]
mod shell_and_youtube;

struct TrackedBackend {
    inner: RecordingWebView,
    drop_log: Rc<RefCell<Vec<&'static str>>>,
    label: &'static str,
    scripts: Rc<RefCell<Vec<String>>>,
}

impl Drop for TrackedBackend {
    fn drop(&mut self) {
        self.drop_log.borrow_mut().push(self.label);
    }
}

impl WebViewBackend for TrackedBackend {
    fn load_url(&mut self, url: &str) -> Result<(), LoadRefused> {
        self.inner.load_url(url)
    }
    fn load_file(&mut self, path_or_url: &str) -> Result<(), LoadRefused> {
        self.inner.load_file(path_or_url)
    }
    fn load_html(&mut self, html: &str) {
        self.inner.load_html(html);
    }
    fn set_inspectable(&mut self, on: bool) {
        self.inner.set_inspectable(on);
    }
    fn go_back(&mut self) {
        self.inner.go_back();
    }
    fn go_forward(&mut self) {
        self.inner.go_forward();
    }
    fn reload(&mut self) {
        self.inner.reload();
    }
    fn stop(&mut self) {
        self.inner.stop();
    }
    fn nav_state(&self) -> NavState {
        self.inner.nav_state()
    }
    fn file_pin(&self) -> Option<FilePin> {
        self.inner.file_pin()
    }
    fn partition(&self) -> String {
        self.inner.partition()
    }
    fn evaluate_script(&mut self, js: &str, done: Box<dyn FnOnce(Result<String, String>)>) {
        self.scripts.borrow_mut().push(js.to_owned());
        self.inner.evaluate_script(js, done);
    }
    fn pump_events(&mut self) {
        self.inner.pump_events();
    }
}

fn scope(gen_id: u64, profile: &str, session: Option<&str>) -> InlinePreviewScope {
    InlinePreviewScope {
        connection_generation: gen_id,
        profile: profile.to_owned(),
        session_id: session.map(str::to_owned),
    }
}

fn make_theme() -> InlinePreviewTheme {
    InlinePreviewTheme {
        foreground: "#111214".into(),
        muted_foreground: "#666".into(),
        accent: "#2563eb".into(),
        border: "#e5e7eb".into(),
        card: "#ffffff".into(),
        font_family: "Inter, sans-serif".into(),
        color_scheme: "light".into(),
    }
}

fn mount_widget_recording(
    host: &mut InlinePreviewHost,
    key: &str,
    html: &str,
    sc: InlinePreviewScope,
    label: &'static str,
    drop_log: &Rc<RefCell<Vec<&'static str>>>,
) -> (
    RecordingWebView,
    Rc<RefCell<Vec<String>>>,
    WebViewInitOptions,
) {
    let seen_opts: Rc<RefCell<Option<WebViewInitOptions>>> = Rc::new(RefCell::new(None));
    let seen_rec: Rc<RefCell<Option<RecordingWebView>>> = Rc::new(RefCell::new(None));
    let scripts: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let theme = make_theme();
    let req = InlineWidgetMount {
        key,
        doc_html: html,
        theme: &theme,
        initial_height: None,
        scope: sc,
    };
    let opts_ref = Rc::clone(&seen_opts);
    let rec_ref = Rc::clone(&seen_rec);
    let scripts_ref = Rc::clone(&scripts);
    let log_ref = Rc::clone(drop_log);
    host.mount_widget_with(req, move |cfg, opts, browser_host| {
        *opts_ref.borrow_mut() = Some(opts.clone());
        let rec = RecordingWebView::with_options(cfg, opts, browser_host);
        *rec_ref.borrow_mut() = Some(rec.clone());
        Ok((
            Box::new(TrackedBackend {
                inner: rec,
                drop_log: log_ref,
                label,
                scripts: scripts_ref,
            }),
            None,
        ))
    })
    .unwrap();
    let rec = seen_rec.borrow().clone().unwrap();
    let opts = seen_opts.borrow().clone().unwrap();
    (rec, scripts, opts)
}

#[test]
fn init_options_ephemeral_and_recording_restrictions() {
    let def = WebViewInitOptions::default();
    assert!(!def.ephemeral);
    assert!(def.allow_local_file_scheme);
    assert!(!def.is_inline_preview());

    let portal = WebViewInitOptions::portal("window.__p = 1;");
    assert!(!portal.ephemeral);
    assert!(portal.allow_local_file_scheme);
    assert!(!portal.is_inline_preview());
    assert_eq!(portal.partition.as_deref(), Some(PORTAL_PARTITION));

    let inline = WebViewInitOptions::inline_preview("");
    assert!(inline.ephemeral);
    assert!(!inline.allow_local_file_scheme);
    assert!(inline.is_inline_preview());
    assert_eq!(inline.partition.as_deref(), Some(INLINE_PREVIEW_PARTITION));
    assert_eq!(
        inline.bridge_handlers,
        vec![INLINE_PREVIEW_BRIDGE_HANDLER.to_owned()]
    );
    assert!(inline.user_scripts.is_empty());

    let cfg = WebViewConfig {
        profile: Some("work".into()),
    };
    assert_eq!(inline.resolve_partition(&cfg), INLINE_PREVIEW_PARTITION);
    let ephem_no_part = WebViewInitOptions {
        ephemeral: true,
        ..WebViewInitOptions::default()
    };
    assert_eq!(
        ephem_no_part.resolve_partition(&cfg),
        INLINE_PREVIEW_PARTITION
    );

    let mut rec = RecordingWebView::with_options(
        &cfg,
        &inline,
        BrowserHost::recording(Default::default(), Default::default(), None),
    );
    assert!(rec.is_ephemeral());
    assert!(!rec.allow_local_file_scheme());
    assert_eq!(
        rec.load_file("/etc/hosts"),
        Err(LoadRefused::FileNotAllowed)
    );
    assert_eq!(
        rec.load_url("https://example.com"),
        Err(LoadRefused::UnsupportedScheme)
    );
    assert!(rec.load_url("about:blank").is_ok());
    assert!(
        rec.simulate_preview_request("hermes-preview://tok/index.html", true, None)
            .is_none()
    );
}

#[test]
fn idle_zero_views_single_slot_eviction_and_drop_order() {
    let mut host = InlinePreviewHost::new();
    assert_eq!(host.view_count(), 0);
    assert!(!host.is_mounted());
    assert!(host.active_key().is_none());
    assert!(host.blocks_navigation("https://example.com"));
    assert!(!host.blocks_navigation("about:blank"));

    // Refuse privileged portal partition returned by a misbehaving factory.
    let theme = make_theme();
    let bad = host.mount_widget_with(
        InlineWidgetMount {
            key: "k-portal",
            doc_html: "<p>hi</p>",
            theme: &theme,
            initial_height: None,
            scope: scope(1, "default", Some("s1")),
        },
        |cfg, _, browser_host| {
            let portal_opts = WebViewInitOptions::portal("");
            Ok((
                Box::new(RecordingWebView::with_options(
                    cfg,
                    &portal_opts,
                    browser_host,
                )),
                None,
            ))
        },
    );
    assert!(matches!(
        bad,
        Err(InlinePreviewError::Backend(WebViewError::CreateFailed(_)))
    ));
    assert_eq!(host.view_count(), 0);

    let log: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    let (rec1, _, opts1) = mount_widget_recording(
        &mut host,
        "w1",
        "<p>one</p>",
        scope(1, "default", Some("s1")),
        "backend-1",
        &log,
    );
    assert!(opts1.is_inline_preview());
    assert!(rec1.is_ephemeral());
    assert!(!rec1.allow_local_file_scheme());
    assert!(
        rec1.last_html()
            .unwrap()
            .contains("sandbox=\"allow-scripts\"")
    );
    assert_eq!(host.view_count(), 1);
    assert_eq!(host.active_key(), Some("w1"));
    assert_eq!(host.active_height(), Some(INLINE_PREVIEW_DEFAULT_HEIGHT));

    host.set_native_view_probe(DropProbe::new("native-1", Rc::clone(&log)));
    // Replacing with a new key evicts native-1 before backend-1.
    let (_rec2, _, _) = mount_widget_recording(
        &mut host,
        "w2",
        "<p>two</p>",
        scope(1, "default", Some("s1")),
        "backend-2",
        &log,
    );
    assert_eq!(*log.borrow(), vec!["native-1", "backend-1"]);
    assert_eq!(host.view_count(), 1);
    assert_eq!(host.active_key(), Some("w2"));

    // Scope change evicts native-2 before backend-2.
    host.set_native_view_probe(DropProbe::new("native-2", Rc::clone(&log)));
    assert!(!host.evict_if_scope_changed(&scope(1, "default", Some("s1"))));
    assert!(host.evict_if_scope_changed(&scope(1, "default", Some("s2"))));
    assert_eq!(
        *log.borrow(),
        vec!["native-1", "backend-1", "native-2", "backend-2"]
    );
    assert_eq!(host.view_count(), 0);

    // Drop evicts native-3 before backend-3.
    let (_rec3, _, _) = mount_widget_recording(
        &mut host,
        "w3",
        "<p>three</p>",
        scope(2, "ops", None),
        "backend-3",
        &log,
    );
    host.set_native_view_probe(DropProbe::new("native-3", Rc::clone(&log)));
    drop(host);
    assert_eq!(
        *log.borrow(),
        vec![
            "native-1",
            "backend-1",
            "native-2",
            "backend-2",
            "native-3",
            "backend-3"
        ]
    );
}

#[test]
fn bridge_origin_gate_and_8kib_cap_across_backends() {
    assert_eq!(MAX_INLINE_BRIDGE_BYTES, 8 * 1024);
    assert!(is_inline_preview_source_url(""));
    assert!(is_inline_preview_source_url("about:blank"));
    assert!(is_inline_preview_source_url("ABOUT:BLANK"));
    assert!(!is_inline_preview_source_url("about:blank#x"));
    assert!(!is_inline_preview_source_url("about:srcdoc"));
    assert!(!is_inline_preview_source_url("https://example.com"));
    assert!(!is_inline_preview_source_url("http://127.0.0.1:41937/"));
    assert!(is_inline_preview_blank_url("about:blank"));
    assert!(!is_inline_preview_blank_url(""));

    assert!(is_inline_preview_security_origin("", "", 0));
    assert!(is_inline_preview_security_origin("about", "", 0));
    assert!(!is_inline_preview_security_origin(
        "http",
        "127.0.0.1",
        41937
    ));
    assert!(!is_inline_preview_security_origin(
        "https",
        "example.com",
        443
    ));
    assert!(!is_inline_preview_security_origin("file", "", 0));
    assert!(!is_inline_preview_security_origin(
        "hermes-preview",
        "tok",
        0
    ));

    let handlers = vec![INLINE_PREVIEW_BRIDGE_HANDLER.to_owned()];
    let prefix = r#"{"handler":"wingsInlinePreview","type":"size","pad":""#;
    let suffix = r#""}"#;
    let exact_pad = MAX_INLINE_BRIDGE_BYTES - prefix.len() - suffix.len();
    let exact_json = format!("{prefix}{}{suffix}", "a".repeat(exact_pad));
    assert_eq!(exact_json.len(), MAX_INLINE_BRIDGE_BYTES);
    let over_json = format!("{prefix}{}{suffix}", "a".repeat(exact_pad + 1));
    assert_eq!(over_json.len(), MAX_INLINE_BRIDGE_BYTES + 1);

    // Windows route_web_message.
    assert!(matches!(
        route_web_message(&exact_json, "about:blank", false, None, &handlers),
        WebMessageRoute::Bridge { .. }
    ));
    for (payload, src, is_portal) in [
        (over_json.as_str(), "about:blank", false),
        ("", "about:blank", false),
        (
            r#"{"handler":"wingsInlinePreview","x":"\u0000"}"#,
            "https://evil.example",
            false,
        ),
        (exact_json.as_str(), "", false),
        (exact_json.as_str(), "http://127.0.0.1:41937/", false),
        (exact_json.as_str(), "https://example.com", false),
        (exact_json.as_str(), "about:blank", true),
        (
            r#"{"handler":"hermesExternal","href":"https://x.test"}"#,
            "about:blank",
            false,
        ),
        (
            r#"{"handler":"wingsBridge","type":"size"}"#,
            "about:blank",
            false,
        ),
    ] {
        assert_eq!(
            route_web_message(payload, src, is_portal, None, &handlers),
            WebMessageRoute::Ignore,
            "windows unexpectedly admitted src={src} portal={is_portal}"
        );
    }

    // Linux adapter validation + navigation guard.
    #[cfg(target_os = "linux")]
    {
        use crate::linux::{test_inline_preview_nav_allowed, test_validate_inline_bridge_message};
        assert!(
            test_validate_inline_bridge_message(
                INLINE_PREVIEW_BRIDGE_HANDLER,
                &exact_json,
                "about:blank",
                "about:blank",
                false,
                &handlers,
            )
            .is_some()
        );
        assert!(
            test_validate_inline_bridge_message(
                INLINE_PREVIEW_BRIDGE_HANDLER,
                &exact_json,
                "",
                "",
                false,
                &handlers,
            )
            .is_some()
        );
        for (cur, com, payload, is_portal) in [
            (
                "https://evil.example",
                "about:blank",
                exact_json.as_str(),
                false,
            ),
            (
                "about:blank",
                "https://evil.example",
                exact_json.as_str(),
                false,
            ),
            ("about:blank", "about:blank", over_json.as_str(), false),
            ("about:blank", "about:blank", exact_json.as_str(), true),
        ] {
            assert!(
                test_validate_inline_bridge_message(
                    INLINE_PREVIEW_BRIDGE_HANDLER,
                    payload,
                    cur,
                    com,
                    is_portal,
                    &handlers,
                )
                .is_none(),
                "linux unexpectedly admitted cur={cur} com={com} portal={is_portal}"
            );
        }
        assert!(test_inline_preview_nav_allowed("about:blank", None));
        assert!(!test_inline_preview_nav_allowed(
            "about:blank",
            Some("_blank")
        ));
        assert!(!test_inline_preview_nav_allowed(
            "https://example.com",
            None
        ));
        assert!(!test_inline_preview_nav_allowed(
            "http://127.0.0.1:41937/",
            None
        ));
        assert!(!test_inline_preview_nav_allowed("file:///etc/passwd", None));
    }

    // RecordingWebView origin/main-frame/size gate.
    let mut host = InlinePreviewHost::new();
    let log = Rc::new(RefCell::new(Vec::new()));
    let (rec, _, _) = mount_widget_recording(
        &mut host,
        "w1",
        "<p>x</p>",
        scope(1, "default", Some("s1")),
        "b1",
        &log,
    );
    let tok = host.active_token().unwrap().to_owned();
    let size_msg = json!({ "type": "size", "token": tok, "height": 420 }).to_string();
    assert!(!rec.simulate_inline_preview_message("about:blank", false, &size_msg));
    assert!(!rec.simulate_inline_preview_message("https://example.com", true, &size_msg));
    assert!(!rec.simulate_inline_preview_message("http://127.0.0.1:41937", true, &size_msg));
    assert!(!rec.simulate_inline_preview_message("about:blank", true, &over_json));
    assert!(!rec.simulate_inline_preview_message("about:blank", true, "bad\0msg"));
    assert!(rec.simulate_inline_preview_message("about:blank", true, &size_msg));
    let events = host.drain_events();
    assert_eq!(
        events,
        vec![InlinePreviewEvent::Resized {
            key: "w1".into(),
            height: 420,
        }]
    );
}

#[test]
fn token_size_clamp_and_intent_utf16_throttle_scope() {
    let mut host = InlinePreviewHost::new();
    let log = Rc::new(RefCell::new(Vec::new()));
    let sc1 = scope(1, "default", Some("s1"));
    let (_rec, scripts, _) =
        mount_widget_recording(&mut host, "w1", "<p>x</p>", sc1.clone(), "b1", &log);
    let tok = host.active_token().unwrap().to_owned();
    let t0 = Instant::now();

    // Token checks (wrong, empty, prefix).
    for bad_tok in ["", "wrong", &tok[..tok.len() - 1]] {
        let msg = json!({ "type": "size", "token": bad_tok, "height": 500 }).to_string();
        assert_eq!(
            host.handle_bridge_message_at(INLINE_PREVIEW_BRIDGE_HANDLER, &msg, t0),
            None
        );
    }

    // Size clamp + tolerance + invalid floats.
    assert_eq!(
        frame_size_from_message(50.0, 280),
        Some(INLINE_PREVIEW_MIN_HEIGHT)
    );
    assert_eq!(
        frame_size_from_message(9999.0, 280),
        Some(INLINE_PREVIEW_MAX_HEIGHT)
    );
    assert_eq!(
        frame_size_from_message(280.0 + f64::from(INLINE_PREVIEW_RESIZE_TOLERANCE), 280),
        None
    );
    assert_eq!(
        frame_size_from_message(
            280.0 + f64::from(INLINE_PREVIEW_RESIZE_TOLERANCE) + 1.0,
            280
        ),
        Some(285)
    );
    assert_eq!(frame_size_from_message(f64::NAN, 280), None);
    assert_eq!(frame_size_from_message(f64::INFINITY, 280), None);
    assert_eq!(frame_size_from_message(0.0, 280), None);

    // Unsafe integer id rejected.
    let unsafe_id =
        json!({ "type": "intent", "token": tok, "id": MAX_JS_SAFE_INT + 1, "prompt": "hi" })
            .to_string();
    assert_eq!(
        host.handle_bridge_message_at(INLINE_PREVIEW_BRIDGE_HANDLER, &unsafe_id, t0),
        None
    );

    // Blank prompt -> Invalid ack.
    let blank = json!({ "type": "intent", "token": tok, "id": 1, "prompt": "   " }).to_string();
    assert_eq!(
        host.handle_bridge_message_at(INLINE_PREVIEW_BRIDGE_HANDLER, &blank, t0),
        None
    );
    assert!(scripts.borrow().last().unwrap().contains("\"invalid\""));

    // UTF-16 length: 250 surrogate-pair emojis == 500 units (ok), 251 == 502 (too_long).
    let emoji_502 = "🚀".repeat(251);
    assert_eq!(emoji_502.encode_utf16().count(), 502);
    let over = json!({ "type": "intent", "token": tok, "id": 2, "prompt": emoji_502 }).to_string();
    assert_eq!(
        host.handle_bridge_message_at(INLINE_PREVIEW_BRIDGE_HANDLER, &over, t0),
        None
    );
    assert!(scripts.borrow().last().unwrap().contains("\"too_long\""));

    let ascii_501 = "x".repeat(MAX_INTENT_LENGTH + 1);
    let over_ascii =
        json!({ "type": "intent", "token": tok, "id": 3, "prompt": ascii_501 }).to_string();
    assert_eq!(
        host.handle_bridge_message_at(INLINE_PREVIEW_BRIDGE_HANDLER, &over_ascii, t0),
        None
    );

    let emoji_500 = "🚀".repeat(250);
    assert_eq!(emoji_500.encode_utf16().count(), MAX_INTENT_LENGTH);
    let ok_msg =
        json!({ "type": "intent", "token": tok, "id": 4, "prompt": format!("  {emoji_500}  ") })
            .to_string();
    let ev = host.handle_bridge_message_at(INLINE_PREVIEW_BRIDGE_HANDLER, &ok_msg, t0);
    assert_eq!(
        ev,
        Some(InlinePreviewEvent::Intent {
            key: "w1".into(),
            scope: sc1.clone(),
            mount_id: 1,
            id: Some(4),
            prompt: emoji_500,
        })
    );

    // Throttled within 1000ms.
    let fast = json!({ "type": "intent", "token": tok, "id": 5, "prompt": "again" }).to_string();
    assert_eq!(
        host.handle_bridge_message_at(
            INLINE_PREVIEW_BRIDGE_HANDLER,
            &fast,
            t0 + Duration::from_millis(INTENT_THROTTLE_MS - 1),
        ),
        None
    );
    assert!(scripts.borrow().last().unwrap().contains("\"throttled\""));

    // Allowed again at +1000ms.
    let after = t0 + Duration::from_millis(INTENT_THROTTLE_MS);
    assert!(
        host.handle_bridge_message_at(INLINE_PREVIEW_BRIDGE_HANDLER, &fast, after)
            .is_some()
    );

    // Scope + mount_id guard in dispatch_intent_with; stale intent sends no ack script.
    let stale_scope = scope(2, "default", Some("s1"));
    let scripts_before = scripts.borrow().len();
    let mut called = false;
    assert_eq!(
        host.dispatch_intent_with(&stale_scope, &sc1, 1, Some(5), "again", |_| {
            called = true;
            true
        }),
        IntentAck::Undelivered
    );
    assert!(!called);
    assert_eq!(scripts.borrow().len(), scripts_before);
    assert_eq!(
        host.dispatch_intent_with(&sc1, &sc1, 1, Some(5), "again", |p| p == "again"),
        IntentAck::Ok
    );
    assert_eq!(scripts.borrow().len(), scripts_before + 1);
}

#[test]
fn embed_validation_sandbox_navigation_and_shell_escaping() {
    for bad in [
        "",
        "javascript:alert(1)",
        "data:text/html,hi",
        "file:///etc/passwd",
        "http://example.com/embed",
        "https://user:pass@example.com/embed",
        "http://127.0.0.1:41937/api/health",
        "http://127.0.0.1:41937/__wings/youtube/short",
        "http://127.0.0.1:41937/__wings/youtube/dQw4w9WgXcQ?evil=1",
    ] {
        assert!(validate_embed_iframe_url(bad).is_err(), "accepted {bad}");
    }
    assert!(
        validate_embed_iframe_url("https://platform.twitter.com/embed/Tweet.html?id=1").is_ok()
    );
    assert!(
        validate_embed_iframe_url("http://127.0.0.1:41937/__wings/youtube/dQw4w9WgXcQ?start=12")
            .is_ok()
    );

    let mut host = InlinePreviewHost::new();
    let bad_sandbox = EmbedFrameSpec {
        embed_url: "https://platform.twitter.com/embed/Tweet.html?id=1".into(),
        title: "Tweet".into(),
        sandbox: Some("allow-scripts allow-top-navigation".into()),
        allow: None,
        color_scheme: "light".into(),
        resize_origin: Some(EmbedResizeOrigin::Twitter),
        scrolling_no: true,
        allow_fullscreen: false,
        scroll_gate: None,
    };
    assert!(matches!(
        host.mount_embed_with(
            "tw-bad",
            &bad_sandbox,
            None,
            scope(1, "default", None),
            |cfg, opts, bh| Ok((
                Box::new(RecordingWebView::with_options(cfg, opts, bh)),
                None
            )),
        ),
        Err(InlinePreviewError::InvalidEmbed(_))
    ));
    assert_eq!(host.view_count(), 0);

    let yt_spec = EmbedFrameSpec {
        embed_url: "http://127.0.0.1:41937/__wings/youtube/dQw4w9WgXcQ?start=10".into(),
        title: "Video".into(),
        sandbox: None,
        allow: Some("fullscreen".into()),
        color_scheme: "dark".into(),
        resize_origin: None,
        scrolling_no: true,
        allow_fullscreen: true,
        scroll_gate: None,
    };
    let html = build_embed_shell_html(&yt_spec, "tok123").unwrap();
    assert!(html.contains("object-src 'none'; base-uri 'none'; form-action 'none'"));
    assert!(html.contains("referrerpolicy=\"strict-origin-when-cross-origin\""));
    host.mount_embed_with(
        "yt-1",
        &yt_spec,
        Some(360),
        scope(1, "default", None),
        |cfg, opts, bh| {
            Ok((
                Box::new(RecordingWebView::with_options(cfg, opts, bh)),
                None,
            ))
        },
    )
    .unwrap();
    let tok = host.active_token().unwrap().to_owned();
    // Embed slots never accept widget intents.
    let intent = json!({ "type": "intent", "token": tok, "id": 1, "prompt": "hi" }).to_string();
    assert_eq!(
        host.handle_bridge_message(INLINE_PREVIEW_BRIDGE_HANDLER, &intent),
        None
    );
    assert!(!host.blocks_navigation("about:blank"));
    assert!(!host.blocks_navigation("http://127.0.0.1:41937/__wings/youtube/dQw4w9WgXcQ?start=10"));
    assert!(!host.blocks_navigation("https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ"));
    assert!(host.blocks_navigation("http://127.0.0.1:41937/__wings/youtube/AAAAAAAAAAA"));
    assert!(host.blocks_navigation("http://127.0.0.1:41937/api/health"));
    assert!(host.blocks_navigation("http://127.0.0.1:41937/__wings/bot-screen"));
    assert!(host.blocks_navigation("https://evil.example"));

    // Theme prelude sanitizes injection chars and sits before widget styles.
    let hostile_theme = InlinePreviewTheme {
        foreground: "#fff;</style><script>alert(1)</script>".into(),
        color_scheme: "weird".into(),
        ..make_theme()
    };
    let prelude = theme_prelude(&hostile_theme);
    assert!(!prelude.contains("</style><script>"));
    assert!(prelude.contains("color-scheme:dark"));
    let doc =
        "<html><head><style>body{color:red}</style></head><body>Hi \"quoted\"</body></html>\0";
    let shell = build_inline_preview_shell_html(doc, "tok</script>\u{2028}", &hostile_theme);
    assert!(shell.contains("sandbox=\"allow-scripts\""));
    assert!(!shell.contains("allow-same-origin"));
    assert!(!shell.contains('\0'));
    assert!(!shell.contains("tok</script>"));
    assert!(shell.contains("Hi &quot;quoted&quot;"));
}

#[test]
fn stale_intent_ack_ignored_after_widget_replacement() {
    let mut host = InlinePreviewHost::new();
    let log = Rc::new(RefCell::new(Vec::new()));
    let (sc1, sc2) = (
        scope(1, "default", Some("s1")),
        scope(1, "default", Some("s2")),
    );
    let _ = mount_widget_recording(&mut host, "w1", "<p>1</p>", sc1.clone(), "b1", &log);
    let (_, s2, _) = mount_widget_recording(&mut host, "w2", "<p>2</p>", sc2.clone(), "b2", &log);
    assert_eq!(
        host.dispatch_intent_with(&sc1, &sc2, 1, Some(1), "a", |_| panic!("stale")),
        IntentAck::Undelivered
    );
    assert!(!host.reply_intent_ack(1, 1, &IntentAck::Ok));
    assert!(s2.borrow().is_empty());
    let (_, s3, _) = mount_widget_recording(&mut host, "w3", "<p>3</p>", sc2.clone(), "b3", &log);
    assert_eq!(
        host.dispatch_intent_with(&sc2, &sc2, 2, Some(1), "b", |_| panic!("stale")),
        IntentAck::Undelivered
    );
    assert!(!host.reply_intent_ack(2, 1, &IntentAck::Undelivered));
    let theme = make_theme();
    let req = InlineWidgetMount {
        key: "w3",
        doc_html: "<p>re</p>",
        theme: &theme,
        initial_height: None,
        scope: sc2.clone(),
    };
    host.mount_widget_with(req, |_, _, _| panic!("expected reuse"))
        .unwrap();
    assert_eq!(
        host.dispatch_intent_with(&sc2, &sc2, 3, Some(1), "c", |_| panic!("stale")),
        IntentAck::Undelivered
    );
    assert!(s3.borrow().is_empty());
    assert_eq!(
        host.dispatch_intent_with(&sc2, &sc2, 4, Some(1), "d", |_| false),
        IntentAck::Undelivered
    );
    assert_eq!(s3.borrow().len(), 1);
    assert!(s3.borrow()[0].contains("\"undelivered\""));
}
