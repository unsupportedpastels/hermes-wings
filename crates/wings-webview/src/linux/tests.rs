//! Headless unit tests for the Linux `WebKitGTK` 4.1 `dlopen` backend (no X11 or `gtk_init`).

use std::cell::{Cell, RefCell};
use std::ffi::{OsStr, OsString, c_int, c_uint, c_ulong};
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::Instant;

use super::adapter::{
    BridgeMessageInput, EXTERNAL_HANDLER, MAX_BRIDGE_PAYLOAD_BYTES, NavActionInput,
    NavActionOutcome, canonical_portal_origin, clamp_progress, evaluate_navigation_action,
    filter_bridge_handlers, is_allowed_portal_origin, is_attachment_disposition, is_http_or_https,
    parse_external_handoff, permission_name_from_gtype, target_is_main_for_frame,
    user_media_permission_name, validate_bridge_message,
};
use super::env::{
    HostOps, X11Host, display_available_with, partition_dirs_with, physical_rect_for,
    sanitize_partition_dir,
};
use super::ffi::{
    Error, GdkRgba, NAV_TYPE_LINK_CLICKED, OpaquePtr, SONAME_GLIB, SONAME_WEBKIT, load_api,
    probe_library, probe_symbol,
};
use super::scheme::{is_preview_scheme_url, reason_phrase, sanitize_headers};
use crate::bridge::PORTAL_BRIDGE_HANDLER;
use crate::embed::PORTAL_EMBED_BRIDGE_HANDLER;
use crate::policy::{self, FileGate, FileScopeContext, HostNavTracker, NavBlock, NavBlockKind};

#[test]
fn dlopen_missing_library_and_nul_return_unavailable() {
    let err = probe_library("libwings_definitely_missing_9999.so.0").unwrap_err();
    assert!(matches!(err, Error::Unavailable(_)), "got {err:?}");
    let err_nul = probe_library("libglib\0bad.so").unwrap_err();
    assert!(matches!(err_nul, Error::Unavailable(_)), "got {err_nul:?}");
    assert!(err.to_string().contains("unavailable"));
}

#[test]
fn dlopen_missing_symbol_returns_unavailable() {
    if probe_library(SONAME_GLIB).is_ok() {
        let err = probe_symbol(SONAME_GLIB, "wings_nonexistent_symbol_9999").unwrap_err();
        assert!(matches!(err, Error::Unavailable(_)), "got {err:?}");
    }
}

#[test]
fn dlopen_webkitgtk_symbol_table_probe_without_gtk_init() {
    if probe_library(SONAME_WEBKIT).is_ok() {
        assert!(
            load_api().is_ok(),
            "WebKitGTK 4.1 is installed, so all required symbols must resolve: {:?}",
            load_api().err()
        );
        assert!(super::webkit_present());
    } else {
        assert!(matches!(load_api(), Err(Error::Unavailable(_))));
    }
}

#[test]
fn display_availability_requires_x11_without_wayland() {
    let some = Some(OsStr::new(":99"));
    let empty = Some(OsStr::new(""));
    let wl = Some(OsStr::new("wayland-0"));
    assert!(display_available_with(some, None));
    assert!(display_available_with(some, empty));
    assert!(!display_available_with(None, None));
    assert!(!display_available_with(empty, None));
    assert!(!display_available_with(some, wl));
    assert!(!display_available_with(None, wl));
}

#[test]
fn partition_dirs_are_safe_deterministic_and_honor_xdg() {
    let a = sanitize_partition_dir("persist:hermes-portal");
    let b = sanitize_partition_dir("persist_hermes-portal");
    assert_eq!(a, sanitize_partition_dir("persist:hermes-portal"));
    assert_ne!(a, b);
    for raw in ["", "///", "../etc/passwd", "persist:hermes-preview-work"] {
        let slug = sanitize_partition_dir(raw);
        assert!(!slug.is_empty());
        assert!(!slug.contains(".."));
        assert!(
            slug.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        );
    }
    let (data, cache) = partition_dirs_with("persist:hermes-portal", |k| match k {
        "XDG_DATA_HOME" => Some(OsString::from("/tmp/xdg-data")),
        "XDG_CACHE_HOME" => Some(OsString::from("/tmp/xdg-cache")),
        _ => None,
    })
    .expect("valid XDG vars");
    assert!(data.starts_with(PathBuf::from("/tmp/xdg-data/hermes-wings/webkit")));
    assert!(cache.starts_with(PathBuf::from("/tmp/xdg-cache/hermes-wings/webkit")));

    let (data_rel, cache_rel) = partition_dirs_with("default", |k| match k {
        "XDG_DATA_HOME" => Some(OsString::from("relative/path")),
        "XDG_CACHE_HOME" => Some(OsString::from("/tmp/a/../b")),
        "HOME" => Some(OsString::from("/tmp/userhome")),
        _ => None,
    })
    .expect("falls back to valid HOME");
    assert!(data_rel.starts_with(Path::new("/tmp/userhome/.local/share/hermes-wings/webkit")));
    assert!(cache_rel.starts_with(Path::new("/tmp/userhome/.cache/hermes-wings/webkit")));

    // Missing or invalid XDG/HOME must fail closed instead of falling back to shared `/tmp`.
    assert_eq!(partition_dirs_with("default", |_| None), None);
    assert_eq!(
        partition_dirs_with("default", |k| match k {
            "XDG_DATA_HOME" => Some(OsString::from("/tmp/xdg-data")),
            _ => None,
        }),
        None
    );
    assert_eq!(
        partition_dirs_with("default", |k| match k {
            "HOME" => Some(OsString::from("relative/home")),
            _ => None,
        }),
        None
    );
}

#[test]
fn physical_rect_and_rgba_and_progress_helpers() {
    assert_eq!(
        physical_rect_for(10.0, 20.0, 100.0, 50.0, 1.5),
        Some((15, 30, 150, 75))
    );
    assert_eq!(
        physical_rect_for(0.4, 0.4, 10.2, 10.2, 1.0),
        Some((0, 0, 11, 11))
    );
    assert_eq!(
        physical_rect_for(0.0, 0.0, 0.05, 0.05, 1.0),
        Some((0, 0, 1, 1))
    );
    for bad in [
        (0.0, 0.0, 0.0, 10.0, 1.0),
        (0.0, 0.0, 10.0, -1.0, 1.0),
        (0.0, 0.0, 10.0, 10.0, 0.0),
        (f32::NAN, 0.0, 10.0, 10.0, 1.0),
        (0.0, 0.0, f32::INFINITY, 10.0, 1.0),
    ] {
        assert_eq!(physical_rect_for(bad.0, bad.1, bad.2, bad.3, bad.4), None);
    }
    let c = GdkRgba::from_rgba(0, 255, 0, 255);
    assert_eq!((c.red, c.green, c.blue, c.alpha), (0.0, 1.0, 0.0, 1.0));
    assert_eq!(clamp_progress(-0.5), 0.0);
    assert_eq!(clamp_progress(1.5), 1.0);
    assert_eq!(clamp_progress(f64::NAN), 0.0);
    assert_eq!(clamp_progress(0.5), 0.5);
}

#[test]
fn external_handoff_rejects_untrusted_malformed_and_disallowed_schemes() {
    assert_eq!(
        parse_external_handoff(r#"{"href":"https://example.com/a","trusted":true,"button":0}"#),
        Some("https://example.com/a".to_owned())
    );
    assert_eq!(
        parse_external_handoff(r#"{"href":"http://127.0.0.1:8080/x","trusted":true,"button":0}"#),
        Some("http://127.0.0.1:8080/x".to_owned())
    );
    for bad in [
        "",
        "not json",
        r#"{"href":"https://example.com","trusted":false,"button":0}"#,
        r#"{"href":"https://example.com","trusted":true,"button":1}"#,
        r#"{"href":"https://example.com","trusted":true,"button":2}"#,
        r#"{"href":"https://example.com","trusted":"true","button":0}"#,
        r#"{"href":"https://example.com","trusted":true}"#,
        r#"{"href":"javascript:alert(1)","trusted":true,"button":0}"#,
        r#"{"href":"file:///etc/passwd","trusted":true,"button":0}"#,
        r#"{"href":"mailto:a@example.com","trusted":true,"button":0}"#,
        "{\"href\":\"https://example.com/\0x\",\"trusted\":true,\"button\":0}",
    ] {
        assert_eq!(parse_external_handoff(bad), None, "bad={bad:?}");
    }
}

#[test]
fn bridge_message_validation_and_portal_origin_pinning() {
    let handlers = filter_bridge_handlers(&[
        PORTAL_BRIDGE_HANDLER.to_owned(),
        format!(" {PORTAL_EMBED_BRIDGE_HANDLER} "),
        EXTERNAL_HANDLER.to_owned(),
        "bad\0name".to_owned(),
        "   ".to_owned(),
        PORTAL_BRIDGE_HANDLER.to_owned(),
    ]);
    assert_eq!(
        handlers,
        vec![PORTAL_BRIDGE_HANDLER, PORTAL_EMBED_BRIDGE_HANDLER]
    );
    let pinned = "http://127.0.0.1:41937";
    assert_eq!(canonical_portal_origin(pinned).as_deref(), Some(pinned));
    assert!(is_allowed_portal_origin(
        pinned,
        "http://127.0.0.1:41937/settings"
    ));
    assert!(!is_allowed_portal_origin(
        pinned,
        "http://127.0.0.1:41938/settings"
    ));
    assert!(!is_allowed_portal_origin(
        pinned,
        "https://127.0.0.1:41937/"
    ));
    assert!(!is_allowed_portal_origin(
        pinned,
        "http://user@127.0.0.1:41937/"
    ));
    assert!(!is_allowed_portal_origin(pinned, "http://localhost:41937/"));
    assert!(is_http_or_https("HTTPS://example.com") && !is_http_or_https("file:///tmp/a"));

    let payload = r#"{"v":1,"kind":"evt","type":"guest.ready","payload":{}}"#;
    let check = |handler, body, cur, comm, origin| {
        validate_bridge_message(&BridgeMessageInput {
            handler,
            payload: body,
            current_uri: cur,
            committed_uri: comm,
            is_portal: true,
            portal_origin: origin,
            bridge_handlers: &handlers,
        })
    };
    assert_eq!(
        check(
            PORTAL_BRIDGE_HANDLER,
            payload,
            "http://127.0.0.1:41937/a",
            pinned,
            Some(pinned)
        ),
        Some(payload.to_owned())
    );
    assert_eq!(
        check(EXTERNAL_HANDLER, payload, pinned, pinned, Some(pinned)),
        None
    );
    assert_eq!(
        check("unknown", payload, pinned, pinned, Some(pinned)),
        None
    );
    assert_eq!(
        check(PORTAL_BRIDGE_HANDLER, "", pinned, pinned, Some(pinned)),
        None
    );
    assert_eq!(
        check(PORTAL_BRIDGE_HANDLER, "a\0b", pinned, pinned, Some(pinned)),
        None
    );
    assert_eq!(
        check(PORTAL_BRIDGE_HANDLER, payload, pinned, pinned, None),
        None
    );
    assert_eq!(
        check(
            PORTAL_BRIDGE_HANDLER,
            payload,
            "https://evil.example/",
            pinned,
            Some(pinned)
        ),
        None
    );
    assert_eq!(
        check(
            PORTAL_BRIDGE_HANDLER,
            payload,
            pinned,
            "https://evil.example/",
            Some(pinned)
        ),
        None
    );
    let huge = "x".repeat(MAX_BRIDGE_PAYLOAD_BYTES + 1);
    assert_eq!(
        check(PORTAL_BRIDGE_HANDLER, &huge, pinned, pinned, Some(pinned)),
        None
    );
}

#[test]
fn navigation_policy_adapter_enforces_portal_and_popup_and_scheme_rules() {
    let scope = FileScopeContext::from_env();
    let gate = FileGate::default();
    let pinned = "http://127.0.0.1:5000";
    let mut hn = HostNavTracker::default();
    hn.committed_url = pinned.to_owned();

    // User-gesture link click to external https opens externally from portal.
    let res = evaluate_navigation_action(
        &NavActionInput {
            url: "https://example.com/docs",
            frame_name: None,
            nav_type: NAV_TYPE_LINK_CLICKED,
            is_user_gesture: true,
            is_redirect: false,
            is_portal: true,
            portal_origin: Some(pinned),
            nav_key: 1,
            now: Instant::now(),
        },
        &mut hn,
        &gate,
        &scope,
        || {},
    );
    assert_eq!(
        res,
        NavActionOutcome::OpenExternal("https://example.com/docs".to_owned())
    );

    // Non-gesture off-origin portal navigation is blocked.
    let res = evaluate_navigation_action(
        &NavActionInput {
            url: "https://evil.example/",
            frame_name: None,
            nav_type: NAV_TYPE_LINK_CLICKED,
            is_user_gesture: false,
            is_redirect: false,
            is_portal: true,
            portal_origin: Some(pinned),
            nav_key: 2,
            now: Instant::now(),
        },
        &mut hn,
        &gate,
        &scope,
        || {},
    );
    assert_eq!(
        res,
        NavActionOutcome::Block {
            url: "https://evil.example/".to_owned(),
            reason: NavBlock::ExternalProtocol,
            kind: NavBlockKind::NavigationDenied,
        }
    );

    // Same-origin `_blank` frame is denied as popup.
    let res = evaluate_navigation_action(
        &NavActionInput {
            url: "http://127.0.0.1:5000/popup",
            frame_name: Some("_blank"),
            nav_type: NAV_TYPE_LINK_CLICKED,
            is_user_gesture: true,
            is_redirect: false,
            is_portal: true,
            portal_origin: Some(pinned),
            nav_key: 3,
            now: Instant::now(),
        },
        &mut hn,
        &gate,
        &scope,
        || {},
    );
    assert_eq!(
        res,
        NavActionOutcome::DenyPopup {
            origin: "http://127.0.0.1:5000".to_owned(),
        }
    );

    // Top-level `data:` is blocked.
    let res = evaluate_navigation_action(
        &NavActionInput {
            url: "data:text/html,<script>alert(1)</script>",
            frame_name: Some("_top"),
            nav_type: 5,
            is_user_gesture: false,
            is_redirect: false,
            is_portal: false,
            portal_origin: None,
            nav_key: 4,
            now: Instant::now(),
        },
        &mut hn,
        &gate,
        &scope,
        || {},
    );
    assert!(matches!(
        res,
        NavActionOutcome::Block {
            reason: NavBlock::TopLevelData,
            ..
        }
    ));

    // Redirect off portal origin is blocked even when user_gesture is set.
    let res = evaluate_navigation_action(
        &NavActionInput {
            url: "https://example.com/redir",
            frame_name: None,
            nav_type: NAV_TYPE_LINK_CLICKED,
            is_user_gesture: true,
            is_redirect: true,
            is_portal: true,
            portal_origin: Some(pinned),
            nav_key: 5,
            now: Instant::now(),
        },
        &mut hn,
        &gate,
        &scope,
        || {},
    );
    assert!(matches!(res, NavActionOutcome::Block { .. }));
}

#[test]
fn frame_classification_permissions_and_scheme_helpers() {
    assert_eq!(target_is_main_for_frame(None), Some(true));
    assert_eq!(target_is_main_for_frame(Some("")), Some(true));
    assert_eq!(target_is_main_for_frame(Some("_self")), Some(true));
    assert_eq!(target_is_main_for_frame(Some("_TOP")), Some(true));
    assert_eq!(target_is_main_for_frame(Some("_parent")), Some(true));
    assert_eq!(target_is_main_for_frame(Some("_blank")), None);
    assert_eq!(target_is_main_for_frame(Some(" _BLANK ")), None);
    assert_eq!(target_is_main_for_frame(Some("child_frame")), Some(true));

    for ty in [
        "WebKitGeolocationPermissionRequest",
        "WebKitNotificationPermissionRequest",
        "WebKitUserMediaPermissionRequest",
        "WebKitDeviceInfoPermissionRequest",
        "WebKitClipboardPermissionRequest",
        "WebKitPointerLockPermissionRequest",
        "WebKitMediaKeySystemPermissionRequest",
        "WebKitWebsiteDataAccessPermissionRequest",
        "WebKitXRPermissionRequest",
        "WebKitInstallMissingMediaPluginsPermissionRequest",
        "UnknownType",
    ] {
        assert!(
            !policy::is_permission_allowed(permission_name_from_gtype(ty)),
            "{ty}"
        );
        assert!(
            !policy::is_portal_permission_allowed(permission_name_from_gtype(ty)),
            "portal {ty}"
        );
    }
    for (audio, video, display, expected, portal_ok) in [
        (false, false, false, "unknown", false),
        (true, false, false, "audioCapture", true),
        (false, true, false, "videoCapture", false),
        (true, true, false, "videoCapture", false),
        (false, false, true, "display-capture", false),
        (true, false, true, "display-capture", false),
        (false, true, true, "display-capture", false),
        (true, true, true, "display-capture", false),
    ] {
        let name = user_media_permission_name(audio, video, display);
        assert_eq!(name, expected, "({audio},{video},{display})");
        assert_eq!(policy::is_portal_permission_allowed(name), portal_ok);
        assert!(!policy::is_permission_allowed(name));
    }

    assert!(is_attachment_disposition(Some(
        "attachment; filename=a.zip"
    )));
    assert!(is_attachment_disposition(Some("  ATTACHMENT")));
    assert!(!is_attachment_disposition(Some("inline")));
    assert!(!is_attachment_disposition(None));

    assert!(is_preview_scheme_url("hermes-preview://tok/sec/index.html"));
    assert!(is_preview_scheme_url("HERMES-PREVIEW://tok/sec/index.html"));
    assert!(!is_preview_scheme_url("https://example.com"));
    assert!(!is_preview_scheme_url("hermes-preview://tok/sec/a\r\nb"));
    assert!(!is_preview_scheme_url("hermes-preview://tok/sec/a\0b"));
    assert_eq!(reason_phrase(200), "OK");
    assert_eq!(reason_phrase(206), "Partial Content");
    assert_eq!(reason_phrase(416), "Range Not Satisfiable");
    assert_eq!(reason_phrase(500), "Error");

    let headers = vec![
        ("Content-Type".into(), "text/html".into()),
        ("Bad\r\nHeader".into(), "1".into()),
        ("Bad:Header".into(), "1".into()),
        ("Bad-Val".into(), "x\ny".into()),
        ("".into(), "1".into()),
        ("Referrer-Policy".into(), "no-referrer".into()),
    ];
    assert_eq!(
        sanitize_headers(&headers),
        vec![
            ("Content-Type", "text/html"),
            ("Referrer-Policy", "no-referrer")
        ]
    );
}

#[derive(Default)]
struct FakeHostOps {
    log: RefCell<Vec<String>>,
    gdk_dpy: usize,
    x_dpy: usize,
    host_window: usize,
    gdk_win: usize,
    host_xid: c_ulong,
    reparent_err: c_int,
    destroyed: Cell<bool>,
}

impl FakeHostOps {
    fn ready() -> Self {
        Self {
            log: RefCell::new(Vec::new()),
            gdk_dpy: 0x1000,
            x_dpy: 0x2000,
            host_window: 0x3000,
            gdk_win: 0x4000,
            host_xid: 0x5000,
            reparent_err: 0,
            destroyed: Cell::new(false),
        }
    }

    fn record(&self, entry: impl Into<String>) {
        self.log.borrow_mut().push(entry.into());
    }

    fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.borrow_mut())
    }
}

fn tag(p: OpaquePtr) -> &'static str {
    match p as usize {
        0x1000 => "gdk_dpy",
        0x2000 => "x_dpy",
        0x3000 => "host",
        0x4000 => "gdk_win",
        0x6000 => "wv",
        _ => "other",
    }
}

macro_rules! impl_fake_void {
    ($($fn:ident($($arg:ident: $ty:ty),*) => $fmt:expr;)*) => {
        $(fn $fn(&self, $($arg: $ty),*) { self.record($fmt); })*
    };
}

impl HostOps for FakeHostOps {
    fn default_display(&self) -> OpaquePtr {
        self.record("default_display");
        self.gdk_dpy as OpaquePtr
    }
    fn x_display(&self, gdk_dpy: OpaquePtr) -> OpaquePtr {
        self.record(format!("x_display({})", tag(gdk_dpy)));
        self.x_dpy as OpaquePtr
    }
    fn trap_pop(&self, _: OpaquePtr) -> c_int {
        self.record(format!("trap_pop={}", self.reparent_err));
        self.reparent_err
    }
    fn new_toplevel_window(&self) -> OpaquePtr {
        self.record("new_toplevel_window");
        self.host_window as OpaquePtr
    }
    fn widget_window(&self, w: OpaquePtr) -> OpaquePtr {
        self.record(format!("widget_window({})", tag(w)));
        self.gdk_win as OpaquePtr
    }
    fn gdk_window_xid(&self, g: OpaquePtr) -> c_ulong {
        self.record(format!("gdk_xid({})", tag(g)));
        self.host_xid
    }
    fn window_is_destroyed(&self, _: OpaquePtr) -> bool {
        self.destroyed.get()
    }
    impl_fake_void! {
        trap_push(_d: OpaquePtr) => "trap_push";
        trap_pop_ignored(_d: OpaquePtr) => "trap_pop_ignored";
        set_decorated(w: OpaquePtr, v: bool) => format!("set_decorated({},{v})", tag(w));
        set_skip_taskbar_hint(w: OpaquePtr, v: bool) => format!("set_skip_taskbar({},{v})", tag(w));
        set_skip_pager_hint(w: OpaquePtr, v: bool) => format!("set_skip_pager({},{v})", tag(w));
        set_default_size(w: OpaquePtr, a: c_int, b: c_int) => format!("set_default_size({},{a},{b})", tag(w));
        realize_widget(w: OpaquePtr) => format!("realize({})", tag(w));
        reparent_window(_d: OpaquePtr, c: c_ulong, p: c_ulong) => format!("reparent(0x{c:x},0x{p:x})");
        container_add(c: OpaquePtr, ch: OpaquePtr) => format!("container_add({},{})", tag(c), tag(ch));
        x_move_resize(_d: OpaquePtr, id: c_ulong, x: c_int, y: c_int, w: c_uint, h: c_uint) => format!("x_mr(0x{id:x},{x},{y},{w},{h})");
        gdk_move_resize(g: OpaquePtr, x: c_int, y: c_int, w: c_int, h: c_int) => format!("gdk_mr({},{x},{y},{w},{h})", tag(g));
        window_resize(w: OpaquePtr, a: c_int, b: c_int) => format!("win_resize({},{a},{b})", tag(w));
        set_size_request(w: OpaquePtr, a: c_int, b: c_int) => format!("size_req({},{a},{b})", tag(w));
        show_all(w: OpaquePtr) => format!("show_all({})", tag(w));
        hide(w: OpaquePtr) => format!("hide({})", tag(w));
        destroy_widget(w: OpaquePtr) => format!("destroy({})", tag(w));
        flush(_d: OpaquePtr) => "flush";
        ref_object(o: OpaquePtr) => format!("ref({})", tag(o));
        unref_object(o: OpaquePtr) => format!("unref({})", tag(o));
    }
}

#[test]
fn x11_host_lifecycle_realizes_reparents_then_adopts_and_tears_down() {
    let ops = FakeHostOps::ready();
    let wv = 0x6000 as OpaquePtr;
    let host = X11Host::create_with(&ops, 0x9000, wv).expect("create");
    assert_eq!(
        (host.host_window(), host.webview()),
        (0x3000 as OpaquePtr, wv)
    );
    assert_eq!(
        ops.take_log(),
        [
            "default_display",
            "x_display(gdk_dpy)",
            "new_toplevel_window",
            "ref(host)",
            "set_decorated(host,false)",
            "set_skip_taskbar(host,true)",
            "set_skip_pager(host,true)",
            "set_default_size(host,1,1)",
            "realize(host)",
            "widget_window(host)",
            "ref(gdk_win)",
            "gdk_xid(gdk_win)",
            "trap_push",
            "reparent(0x5000,0x9000)",
            "trap_pop=0",
            "container_add(host,wv)",
        ]
    );

    host.apply_bounds_with(&ops, 10, -5, 0, 240);
    assert_eq!(
        ops.take_log(),
        [
            "trap_push",
            "x_mr(0x5000,10,-5,1,240)",
            "gdk_mr(gdk_win,10,-5,1,240)",
            "win_resize(host,1,240)",
            "size_req(wv,1,240)",
            "flush",
            "trap_pop_ignored",
        ]
    );

    host.apply_visible_with(&ops, true);
    assert_eq!(
        ops.take_log(),
        ["trap_push", "show_all(host)", "flush", "trap_pop_ignored"]
    );
    host.apply_visible_with(&ops, false);
    assert_eq!(
        ops.take_log(),
        ["trap_push", "hide(host)", "flush", "trap_pop_ignored"]
    );

    ops.destroyed.set(true);
    host.apply_bounds_with(&ops, 0, 0, 100, 100);
    host.apply_visible_with(&ops, true);
    assert!(ops.take_log().is_empty());

    host.destroy_with(&ops, true);
    assert_eq!(
        ops.take_log(),
        [
            "trap_push",
            "destroy(host)",
            "flush",
            "trap_pop_ignored",
            "unref(wv)",
            "unref(host)",
            "unref(gdk_win)"
        ]
    );

    let ops_ext = FakeHostOps::ready();
    let host_ext = X11Host::create_with(&ops_ext, 0x9000, wv).expect("create ext");
    ops_ext.take_log();
    host_ext.destroy_with(&ops_ext, false);
    assert_eq!(
        ops_ext.take_log(),
        ["unref(wv)", "unref(host)", "unref(gdk_win)"]
    );
}

#[test]
fn x11_host_create_errors_leave_webview_untouched_and_balance_refs() {
    let wv = 0x6000 as OpaquePtr;
    let count = |log: &[String], needle: &str| log.iter().filter(|e| e.as_str() == needle).count();

    let zero_parent = FakeHostOps::ready();
    assert!(matches!(
        X11Host::create_with(&zero_parent, 0, wv),
        Err(Error::InitFailed(_))
    ));
    assert!(zero_parent.take_log().is_empty());

    let no_dpy = FakeHostOps {
        gdk_dpy: 0,
        ..FakeHostOps::ready()
    };
    assert!(matches!(
        X11Host::create_with(&no_dpy, 0x9000, ptr::null_mut()),
        Err(Error::Unavailable(_))
    ));

    let no_gdk = FakeHostOps {
        gdk_win: 0,
        ..FakeHostOps::ready()
    };
    assert!(matches!(
        X11Host::create_with(&no_gdk, 0x9000, wv),
        Err(Error::InitFailed(_))
    ));
    let log = no_gdk.take_log();
    assert!(log.iter().all(|e| !e.contains("wv")));
    assert_eq!(
        (
            count(&log, "ref(host)"),
            count(&log, "unref(host)"),
            count(&log, "destroy(host)")
        ),
        (1, 1, 1)
    );

    let zero_xid = FakeHostOps {
        host_xid: 0,
        ..FakeHostOps::ready()
    };
    assert!(matches!(
        X11Host::create_with(&zero_xid, 0x9000, wv),
        Err(Error::InitFailed(_))
    ));
    let log = zero_xid.take_log();
    assert!(log.iter().all(|e| !e.contains("wv")));
    assert_eq!(
        (count(&log, "unref(host)"), count(&log, "unref(gdk_win)")),
        (1, 1)
    );

    let bad_win = FakeHostOps {
        reparent_err: 3,
        ..FakeHostOps::ready()
    };
    assert!(
        matches!(X11Host::create_with(&bad_win, 0x9000, wv), Err(Error::InitFailed(m)) if m.contains("3"))
    );
    let log = bad_win.take_log();
    assert!(log.iter().all(|e| !e.contains("wv")));
    assert_eq!(
        (
            count(&log, "trap_push"),
            count(&log, "trap_pop=3"),
            count(&log, "trap_pop_ignored")
        ),
        (2, 1, 1)
    );
    assert_eq!(
        (
            count(&log, "destroy(host)"),
            count(&log, "unref(host)"),
            count(&log, "unref(gdk_win)")
        ),
        (1, 1, 1)
    );
}
