//! Headless soundness, ABI, redirect, and security regression tests for Linux `WebKitGTK` 4.1.

use std::ffi::{OsStr, c_char, c_int, c_ulong};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use super::adapter::{
    NavActionInput, NavActionOutcome, NavKeyTracker, decode_bridge_bytes,
    evaluate_navigation_action, strip_bridge_token,
};
use super::env::{create_private_dir, env_flag_enabled};
use super::ffi::{
    Error, GClosureNotify, GTK_WINDOW_TOPLEVEL, NAV_TYPE_LINK_CLICKED, OpaquePtr, SONAME_GDK,
    SONAME_GOBJECT, SONAME_GTK, SONAME_JSC, SONAME_X11, connect_signal, drop_box_closure, load_api,
    load_test_symbol, path_to_cstring, probe_library, probe_symbol, take_gpath,
};
use super::scheme::StreamSlot;
use super::scripts::{
    build_bridge_frame_guard_script, clear_jsc_exception, read_jsc_bridge_string,
    read_jsc_string_lossy,
};
use crate::bridge::PORTAL_BRIDGE_HANDLER;
use crate::policy::{self, FileGate, FileScopeContext, HostNavTracker, NavBlock};

// SAFETY: Matches `g_signal_connect_data` C signature in `gobject/gsignal.h` using `GClosureNotify`.
type SignalConnectFn = unsafe extern "C" fn(
    OpaquePtr,
    *const c_char,
    OpaquePtr,
    OpaquePtr,
    Option<extern "C" fn(OpaquePtr, OpaquePtr)>,
    c_int,
) -> c_ulong;
// SAFETY: Matches `void g_object_run_dispose(GObject *)` in `gobject/gobject.h`.
type RunDisposeFn = unsafe extern "C" fn(OpaquePtr);
// SAFETY: Matches `JSCContext *jsc_context_new(void)` in `jsc/JSCContext.h`.
type JscContextNewFn = unsafe extern "C" fn() -> OpaquePtr;
// SAFETY: Matches `JSCValue *jsc_context_evaluate(JSCContext *, const char *, gssize)`.
type JscContextEvalFn = unsafe extern "C" fn(OpaquePtr, *const c_char, isize) -> OpaquePtr;

#[test]
fn named_and_parent_targets_fail_closed_for_data_and_loopback_api() {
    let scope = FileScopeContext::from_env();
    let gate = FileGate::default();
    for target in ["_parent", "_PARENT", "x", "child_frame"] {
        let mut hn = HostNavTracker::default();
        let data_res = evaluate_navigation_action(
            &NavActionInput {
                url: "data:text/html,<script>alert(1)</script>",
                frame_name: Some(target),
                nav_type: NAV_TYPE_LINK_CLICKED,
                is_user_gesture: true,
                is_redirect: false,
                is_portal: false,
                portal_origin: None,
                nav_key: 1,
                now: Instant::now(),
            },
            &mut hn,
            &gate,
            &scope,
            || {},
        );
        assert!(
            matches!(
                data_res,
                NavActionOutcome::Block {
                    reason: NavBlock::TopLevelData,
                    ..
                }
            ),
            "target={target} got {data_res:?}"
        );

        let api_res = evaluate_navigation_action(
            &NavActionInput {
                url: "http://127.0.0.1:8080/api/settings",
                frame_name: Some(target),
                nav_type: NAV_TYPE_LINK_CLICKED,
                is_user_gesture: true,
                is_redirect: false,
                is_portal: false,
                portal_origin: None,
                nav_key: 2,
                now: Instant::now(),
            },
            &mut hn,
            &gate,
            &scope,
            || {},
        );
        assert!(
            matches!(
                api_res,
                NavActionOutcome::Block {
                    reason: NavBlock::LoopbackApi,
                    ..
                }
            ),
            "target={target} got {api_res:?}"
        );
    }
}

#[test]
fn nav_key_tracker_reuses_key_across_redirects_and_clears_orphans() {
    let scope = FileScopeContext::from_env();
    let gate = FileGate::default();
    let now = Instant::now();
    let mut keys = NavKeyTracker::default();
    let mut hn = HostNavTracker::default();

    // 3-hop redirect reuses key 1 across redirect hops so commit clears all taint/pending state.
    let (k1, prev) = keys.for_action(false);
    assert_eq!((k1, prev), (1, 0));
    let _ = evaluate_navigation_action(
        &NavActionInput {
            url: "http://example.com/",
            frame_name: None,
            nav_type: NAV_TYPE_LINK_CLICKED,
            is_user_gesture: true,
            is_redirect: false,
            is_portal: false,
            portal_origin: None,
            nav_key: k1,
            now,
        },
        &mut hn,
        &gate,
        &scope,
        || {},
    );
    let (k2, _) = keys.for_action(true);
    let (k3, _) = keys.for_action(true);
    assert_eq!((k2, k3), (1, 1));
    for url in ["https://example.com/", "https://www.example.com/"] {
        let _ = evaluate_navigation_action(
            &NavActionInput {
                url,
                frame_name: None,
                nav_type: NAV_TYPE_LINK_CLICKED,
                is_user_gesture: true,
                is_redirect: true,
                is_portal: false,
                portal_origin: None,
                nav_key: k2,
                now,
            },
            &mut hn,
            &gate,
            &scope,
            || {},
        );
    }
    assert_eq!(hn.tainted_nav_ptrs, vec![1]);
    assert!(hn.has_pending_server_redirect());
    hn.did_commit_for(keys.current(), "https://www.example.com/".to_owned());
    keys.drain_ended_redirects(&mut hn, 1);
    assert!(hn.tainted_nav_ptrs.is_empty());
    assert!(!hn.has_pending_server_redirect());

    // Blocked redirect in Portal clears pending redirect key while preserving chain taint.
    let pinned = "http://127.0.0.1:5000";
    let (pk, _) = keys.for_action(false);
    let (rk, _) = keys.for_action(true);
    assert_eq!(pk, rk);
    let blocked = evaluate_navigation_action(
        &NavActionInput {
            url: "https://evil.example/",
            frame_name: None,
            nav_type: NAV_TYPE_LINK_CLICKED,
            is_user_gesture: true,
            is_redirect: true,
            is_portal: true,
            portal_origin: Some(pinned),
            nav_key: rk,
            now,
        },
        &mut hn,
        &gate,
        &scope,
        || {},
    );
    assert!(matches!(blocked, NavActionOutcome::Block { .. }));
    keys.clear_cancelled_redirect(&mut hn, rk);
    assert!(hn.tainted_nav_ptrs.is_empty());
    assert!(!hn.has_pending_server_redirect());
    assert!(hn.active_chain_non_local);
    let (ek, _) = keys.for_action(false);
    let ext = evaluate_navigation_action(
        &NavActionInput {
            url: "https://example.com/ok",
            frame_name: None,
            nav_type: NAV_TYPE_LINK_CLICKED,
            is_user_gesture: true,
            is_redirect: false,
            is_portal: true,
            portal_origin: Some(pinned),
            nav_key: ek,
            now,
        },
        &mut hn,
        &gate,
        &scope,
        || {},
    );
    assert_eq!(
        ext,
        NavActionOutcome::OpenExternal("https://example.com/ok".to_owned())
    );

    // Superseded redirected nav is cleaned up when the superseding nav ends.
    let (old_k, _) = keys.for_action(false);
    let (old_r, _) = keys.for_action(true);
    assert_eq!(old_k, old_r);
    hn.did_server_redirect(old_r, "https://hop.example/");
    let (new_k, before_new) = keys.for_action(false);
    assert_ne!(new_k, old_k);
    hn.did_finish(new_k, now);
    keys.drain_ended_redirects(&mut hn, new_k);
    assert!(hn.tainted_nav_ptrs.is_empty());
    assert!(!hn.has_pending_server_redirect());

    // Restore reverts sequence on cancelled non-redirect action.
    keys.restore(before_new);
    assert_eq!(keys.current(), old_k);

    // `_blank` redirect (nav_key = 0) must not insert 0 into `pending_server_redirect_navs`.
    let _ = evaluate_navigation_action(
        &NavActionInput {
            url: "https://evil.example/pop",
            frame_name: Some("_blank"),
            nav_type: NAV_TYPE_LINK_CLICKED,
            is_user_gesture: true,
            is_redirect: true,
            is_portal: true,
            portal_origin: Some(pinned),
            nav_key: 0,
            now,
        },
        &mut hn,
        &gate,
        &scope,
        || {},
    );
    assert!(!hn.has_pending_server_redirect());
}

#[test]
fn portal_blocks_opaque_schemes_and_verifies_bridge_token_guard() {
    let scope = FileScopeContext::from_env();
    let gate = FileGate::default();
    let pinned = "http://127.0.0.1:5000";
    let mut hn = HostNavTracker::default();
    hn.committed_url = pinned.to_owned();

    for url in [
        "blob:http://127.0.0.1:5000/1234",
        "about:srcdoc",
        "data:text/html,<script>alert(1)</script>",
    ] {
        let res = evaluate_navigation_action(
            &NavActionInput {
                url,
                frame_name: None,
                nav_type: 5,
                is_user_gesture: false,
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
        assert!(
            matches!(res, NavActionOutcome::Block { .. }),
            "url={url} got {res:?}"
        );
    }
    let blank = evaluate_navigation_action(
        &NavActionInput {
            url: "about:blank",
            frame_name: None,
            nav_type: 5,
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
    assert!(matches!(blank, NavActionOutcome::Allow { .. }));

    let tok = policy::mint_capability_token();
    assert_eq!(strip_bridge_token("abc:hi", ""), None);
    assert_eq!(strip_bridge_token(r#"{"v":1}"#, &tok), None);
    assert_eq!(strip_bridge_token("deadbeef:hi", &tok), None);
    assert_eq!(
        strip_bridge_token(&format!("{tok}:hello:world"), &tok),
        Some("hello:world")
    );

    assert_eq!(build_bridge_frame_guard_script(&[], &tok, true), None);
    assert_eq!(
        build_bridge_frame_guard_script(&[PORTAL_BRIDGE_HANDLER.to_owned()], "", true),
        None
    );
    assert_eq!(
        build_bridge_frame_guard_script(&[PORTAL_BRIDGE_HANDLER.to_owned()], "not-hex!", true),
        None
    );
    let script = build_bridge_frame_guard_script(
        &[PORTAL_BRIDGE_HANDLER.to_owned(), "a</script>".to_owned()],
        &tok,
        true,
    )
    .expect("guard script");
    assert!(script.contains("window!==window.top"));
    assert!(script.contains("isLoopback"));
    assert!(!script.contains("</script>"));
}

#[test]
fn private_dir_env_flags_paths_and_stream_slots() {
    let base = std::env::temp_dir().join(format!(
        "wings-w81-test-{}-{}",
        std::process::id(),
        policy::mint_capability_token()
    ));
    let dir = base.join("nested").join("part");
    create_private_dir(&dir).expect("create 0o700 dir");
    let mode = std::fs::symlink_metadata(&dir)
        .expect("stat")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700);

    let link = base.join("link");
    std::os::unix::fs::symlink(&dir, &link).expect("symlink");
    assert!(matches!(
        create_private_dir(&link),
        Err(Error::InitFailed(_))
    ));

    let file = base.join("regular");
    std::fs::write(&file, b"x").expect("write");
    assert!(matches!(
        create_private_dir(&file),
        Err(Error::InitFailed(_))
    ));
    let _ = std::fs::remove_dir_all(&base);

    for falsy in ["", "   ", "0", "false", "FALSE", "no", "off"] {
        assert!(!env_flag_enabled(Some(OsStr::new(falsy))), "{falsy:?}");
    }
    assert!(!env_flag_enabled(None));
    for truthy in ["1", "true", "yes"] {
        assert!(env_flag_enabled(Some(OsStr::new(truthy))), "{truthy:?}");
    }

    let raw_bytes = b"/tmp/nonutf8-\xff-file";
    let raw_path = Path::new(OsStr::from_bytes(raw_bytes));
    assert_eq!(
        path_to_cstring(raw_path).expect("raw bytes").as_bytes(),
        raw_bytes
    );
    let nul_path = Path::new(OsStr::from_bytes(b"/tmp/bad\0name"));
    assert!(path_to_cstring(nul_path).is_err());

    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let s1 = StreamSlot::try_acquire(&COUNTER, 2).expect("slot 1");
    let s2 = StreamSlot::try_acquire(&COUNTER, 2).expect("slot 2");
    assert!(StreamSlot::try_acquire(&COUNTER, 2).is_none());
    drop(s1);
    let s3 = StreamSlot::try_acquire(&COUNTER, 2).expect("slot 3");
    drop((s2, s3));
    assert_eq!(COUNTER.load(Ordering::Acquire), 0);

    assert_eq!(decode_bridge_bytes(b"", 16), None);
    assert_eq!(decode_bridge_bytes(b"abc\0def", 16), None);
    assert_eq!(decode_bridge_bytes(b"\xff\xfe", 16), None);
    assert_eq!(decode_bridge_bytes(b"12345", 4), None);
    assert_eq!(decode_bridge_bytes(b"1234", 4), Some("1234".to_owned()));
}

#[test]
fn gclosure_notify_abi_disposed_gobject_and_jsc_string_bytes() {
    struct DropCounter(Arc<AtomicUsize>);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    extern "C" fn noop_cb(_obj: OpaquePtr, _data: OpaquePtr) {}

    let notify_fn: extern "C" fn(OpaquePtr, OpaquePtr) = drop_box_closure::<DropCounter>;
    let _: GClosureNotify = Some(notify_fn);
    let drops = Arc::new(AtomicUsize::new(0));
    let boxed = Box::into_raw(Box::new(DropCounter(Arc::clone(&drops)))).cast();
    notify_fn(boxed, ptr::null_mut());
    notify_fn(ptr::null_mut(), ptr::null_mut());
    assert_eq!(drops.load(Ordering::SeqCst), 1);

    let Ok(api) = load_api() else {
        return;
    };
    let _: SignalConnectFn = api.g_signal_connect_data;

    let dispose_raw = load_test_symbol(SONAME_GOBJECT, "g_object_run_dispose").expect("dispose");
    // SAFETY: `dispose_raw` is the `g_object_run_dispose` symbol matching `RunDisposeFn`.
    let run_dispose = unsafe { core::mem::transmute_copy::<OpaquePtr, RunDisposeFn>(&dispose_raw) };
    // SAFETY: Allocates a `GCancellable` without GTK init and takes an extra strong ref.
    unsafe {
        let obj = (api.g_cancellable_new)();
        assert!(!obj.is_null());
        (api.g_object_ref)(obj);
        let sig_drops = Arc::new(AtomicUsize::new(0));
        let id = connect_signal(
            api,
            obj,
            "cancelled",
            noop_cb as *const () as OpaquePtr,
            DropCounter(Arc::clone(&sig_drops)),
        )
        .expect("connect cancelled");
        assert_ne!((api.g_signal_handler_is_connected)(obj, id), 0);
        run_dispose(obj);
        assert_eq!((api.g_signal_handler_is_connected)(obj, id), 0);
        assert_eq!(sig_drops.load(Ordering::SeqCst), 1);
        let bad_drops = Arc::new(AtomicUsize::new(0));
        assert!(
            connect_signal(
                api,
                obj,
                "wings-nonexistent-signal",
                noop_cb as *const () as OpaquePtr,
                DropCounter(Arc::clone(&bad_drops)),
            )
            .is_none()
        );
        assert_eq!(bad_drops.load(Ordering::SeqCst), 1);
        (api.g_object_unref)(obj);
        (api.g_object_unref)(obj);

        let raw = b"/tmp/gpath-\xfe.bin\0";
        let buf = (api.g_malloc)(raw.len()).cast::<c_char>();
        ptr::copy_nonoverlapping(raw.as_ptr(), buf.cast::<u8>(), raw.len());
        let got = take_gpath(api, buf).expect("gpath");
        assert_eq!(got.as_os_str().as_bytes(), &raw[..raw.len() - 1]);
    }

    let jsc_new_raw = load_test_symbol(SONAME_JSC, "jsc_context_new").expect("jsc_context_new");
    let eval_raw =
        load_test_symbol(SONAME_JSC, "jsc_context_evaluate").expect("jsc_context_evaluate");
    // SAFETY: `jsc_new_raw` is `jsc_context_new` matching `JscContextNewFn`.
    let jsc_new = unsafe { core::mem::transmute_copy::<OpaquePtr, JscContextNewFn>(&jsc_new_raw) };
    // SAFETY: `eval_raw` is `jsc_context_evaluate` matching `JscContextEvalFn`.
    let jsc_eval = unsafe { core::mem::transmute_copy::<OpaquePtr, JscContextEvalFn>(&eval_raw) };
    // SAFETY: Evaluates pure JS expressions inside an isolated headless `JSCContext`.
    unsafe {
        let ctx = jsc_new();
        let eval = |src: &[u8]| jsc_eval(ctx, src.as_ptr().cast(), src.len() as isize);
        let v_nul = eval(br"'abc\u0000def'");
        assert_eq!(read_jsc_bridge_string(api, v_nul, 64), None);
        assert_eq!(read_jsc_string_lossy(api, v_nul), "abc\0def");
        (api.g_object_unref)(v_nul);

        let v_empty = eval(b"''");
        assert_eq!(read_jsc_bridge_string(api, v_empty, 64), None);
        (api.g_object_unref)(v_empty);

        let v_num = eval(b"42");
        assert_eq!(read_jsc_bridge_string(api, v_num, 64), None);
        (api.g_object_unref)(v_num);

        let v_big = eval(b"'abcdef'");
        assert_eq!(read_jsc_bridge_string(api, v_big, 5), None);
        assert_eq!(
            read_jsc_bridge_string(api, v_big, 6),
            Some("abcdef".to_owned())
        );
        (api.g_object_unref)(v_big);

        // UTF-16 length is 2, UTF-8 byte length is 4.
        let v_emoji = eval(br"'\u{1F600}'");
        assert_eq!(read_jsc_bridge_string(api, v_emoji, 3), None);
        assert_eq!(
            read_jsc_bridge_string(api, v_emoji, 4),
            Some("\u{1F600}".to_owned())
        );
        (api.g_object_unref)(v_emoji);

        let v_cyc = eval(b"var o = {}; o.self = o; o");
        assert!((api.jsc_value_to_json)(v_cyc, 0).is_null());
        assert!(!(api.jsc_context_get_exception)(ctx).is_null());
        clear_jsc_exception(api, v_cyc);
        assert!((api.jsc_context_get_exception)(ctx).is_null());
        (api.g_object_unref)(v_cyc);
        (api.g_object_unref)(ctx);
    }
}

#[test]
fn x11_host_symbols_resolve_and_match_abi() {
    assert_eq!(GTK_WINDOW_TOPLEVEL, 0);
    let groups: &[(&str, &[&str])] = &[
        (
            SONAME_GTK,
            &[
                "gtk_window_new",
                "gtk_window_set_decorated",
                "gtk_window_set_skip_taskbar_hint",
                "gtk_window_set_skip_pager_hint",
                "gtk_window_set_default_size",
                "gtk_window_resize",
                "gtk_container_add",
                "gtk_widget_realize",
                "gtk_widget_get_window",
                "gtk_widget_set_size_request",
                "gtk_widget_show_all",
                "gtk_widget_hide",
                "gtk_widget_destroy",
            ],
        ),
        (
            SONAME_GDK,
            &[
                "gdk_x11_window_get_xid",
                "gdk_x11_display_error_trap_push",
                "gdk_x11_display_error_trap_pop",
                "gdk_x11_display_error_trap_pop_ignored",
                "gdk_window_move_resize",
                "gdk_window_is_destroyed",
            ],
        ),
        (
            SONAME_X11,
            &["XReparentWindow", "XMoveResizeWindow", "XFlush"],
        ),
    ];
    for &(soname, syms) in groups {
        if probe_library(soname).is_ok() {
            for &sym in syms {
                probe_symbol(soname, sym).unwrap_or_else(|e| panic!("{soname}:{sym}: {e}"));
            }
        }
    }
    if let Ok(api) = load_api() {
        // SAFETY: Type alias matches GTK3 `gtk_window_set_*` C ABI; no call is made.
        type FnPtrInt = unsafe extern "C" fn(OpaquePtr, c_int);
        // SAFETY: Matches GTK3 `gtk_window_{set_default_size,resize}` C ABI; no call is made.
        type FnPtr2Int = unsafe extern "C" fn(OpaquePtr, c_int, c_int);
        // SAFETY: Matches GTK3 `gtk_widget_realize` C ABI; no call is made.
        type FnPtr = unsafe extern "C" fn(OpaquePtr);
        // SAFETY: Matches GTK3 `gtk_widget_get_window` C ABI; no call is made.
        type FnPtrToPtr = unsafe extern "C" fn(OpaquePtr) -> OpaquePtr;
        // SAFETY: Matches GDK3 `gdk_x11_window_get_xid` C ABI; no call is made.
        type FnPtrToUlong = unsafe extern "C" fn(OpaquePtr) -> c_ulong;
        // SAFETY: Matches GDK3 `gdk_x11_display_error_trap_pop` C ABI; no call is made.
        type FnPtrToInt = unsafe extern "C" fn(OpaquePtr) -> c_int;
        // SAFETY: Matches Xlib `XReparentWindow` C ABI; no call is made.
        type FnReparent = unsafe extern "C" fn(OpaquePtr, c_ulong, c_ulong, c_int, c_int) -> c_int;
        let _: [FnPtrInt; 3] = [
            api.gtk_window_set_decorated,
            api.gtk_window_set_skip_taskbar_hint,
            api.gtk_window_set_skip_pager_hint,
        ];
        let _: [FnPtr2Int; 2] = [api.gtk_window_set_default_size, api.gtk_window_resize];
        let _: FnPtr = api.gtk_widget_realize;
        let _: FnPtrToPtr = api.gtk_widget_get_window;
        let _: FnPtrToUlong = api.gdk_x11_window_get_xid;
        let _: FnPtrToInt = api.gdk_x11_display_error_trap_pop;
        let _: FnReparent = api.x_reparent_window;
    }
}
