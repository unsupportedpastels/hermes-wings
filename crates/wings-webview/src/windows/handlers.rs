//! WebView2 policy, IPC bridge, navigation, and accelerator event handlers.

use crate::bridge::PORTAL_BRIDGE_HANDLER;
use crate::embed::{PLUGIN_HOST_HANDLER, PORTAL_EMBED_BRIDGE_HANDLER};
use crate::events::{
    MAX_INLINE_BRIDGE_BYTES, is_inline_preview_blank_url, is_inline_preview_handler,
};
use crate::policy;

pub(super) const EXTERNAL_HANDLER: &str = "hermesExternal";
pub(super) const MAX_BRIDGE_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
const VK_OEM_COMMA: u32 = 0xBC;

/// Returns `true` for the embedded Portal bridge handler names.
pub(super) fn is_portal_bridge_handler(name: &str) -> bool {
    matches!(
        name,
        PORTAL_BRIDGE_HANDLER | PORTAL_EMBED_BRIDGE_HANDLER | PLUGIN_HOST_HANDLER
    )
}

/// Returns `true` when `url` starts with an `http:` or `https:` scheme.
pub(super) fn is_http_or_https(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| {
        let s = scheme.trim();
        s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https")
    })
}

/// Parses `raw` into a canonical loopback `http://<host>:<port>` origin (`127.0.0.1` or
/// `localhost`, explicit non-zero port, no userinfo, no control chars or whitespace padding).
pub(super) fn canonical_portal_origin(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.trim() != raw || raw.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    let parsed = url::Url::parse(raw).ok()?;
    if parsed.scheme() != "http" || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let port = parsed.port().filter(|&p| p != 0)?;
    let host = match parsed.host_str()? {
        "127.0.0.1" => "127.0.0.1",
        h if h.eq_ignore_ascii_case("localhost") => "localhost",
        _ => return None,
    };
    Some(format!("http://{host}:{port}"))
}

/// Returns `true` when `pinned` and `candidate` share the exact canonical loopback HTTP origin.
pub(super) fn is_allowed_portal_origin(pinned: &str, candidate: &str) -> bool {
    match (
        canonical_portal_origin(pinned),
        canonical_portal_origin(candidate),
    ) {
        (Some(expected), Some(actual)) => expected == actual,
        _ => false,
    }
}

/// Parsed routing result for an inbound `WebMessageReceived` JSON payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WebMessageRoute {
    Bridge { handler: String, payload: String },
    Ignore,
}

/// Decision for a `NewWindowRequested` event using browser-enforced `IsUserInitiated`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NewWindowAction {
    OpenExternal(String),
    DenyPopup { origin: String },
}

/// Admits user-initiated external `http(s)` `NewWindowRequested` URLs; denies everything else.
pub(super) fn decide_new_window(uri: &str, is_user_initiated: bool) -> NewWindowAction {
    if is_user_initiated && policy::admit_external_url(uri) {
        NewWindowAction::OpenExternal(uri.trim().to_owned())
    } else {
        NewWindowAction::DenyPopup {
            origin: policy::describe_denied_url(uri),
        }
    }
}

/// Routes a `WebMessageAsJson()` payload from the main frame after validating origin and shape.
pub(crate) fn route_web_message(
    raw_json: &str,
    source_url: &str,
    is_portal: bool,
    portal_origin: Option<&str>,
    bridge_handlers: &[String],
) -> WebMessageRoute {
    let only_inline =
        !bridge_handlers.is_empty() && bridge_handlers.iter().all(|h| is_inline_preview_handler(h));
    let max_bytes = if only_inline {
        MAX_INLINE_BRIDGE_BYTES
    } else {
        MAX_BRIDGE_PAYLOAD_BYTES
    };
    if raw_json.is_empty() || raw_json.len() > max_bytes || raw_json.contains('\0') {
        return WebMessageRoute::Ignore;
    }
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw_json) else {
        return WebMessageRoute::Ignore;
    };
    let explicit_handler = parsed
        .as_object()
        .and_then(|obj| obj.get("handler"))
        .and_then(serde_json::Value::as_str);

    // Windows shares the main JS world, so never trust page-supplied `hermesExternal` messages.
    if explicit_handler == Some(EXTERNAL_HANDLER) {
        return WebMessageRoute::Ignore;
    }

    let handler = if let Some(name) = explicit_handler {
        bridge_handlers.iter().find(|h| h.as_str() == name)
    } else if parsed.get("type").and_then(|v| v.as_str()) == Some("guest.pluginHost") {
        // WebView2 posts the envelope itself, without a named WebKit handler.
        bridge_handlers.iter().find(|h| *h == PLUGIN_HOST_HANDLER)
    } else {
        let find = |name| bridge_handlers.iter().find(|h| h.as_str() == name);
        find(PORTAL_BRIDGE_HANDLER).or_else(|| find(PORTAL_EMBED_BRIDGE_HANDLER))
    };
    let Some(handler) = handler else {
        return WebMessageRoute::Ignore;
    };
    if is_inline_preview_handler(handler)
        && (is_portal
            || raw_json.len() > MAX_INLINE_BRIDGE_BYTES
            || !is_inline_preview_blank_url(source_url))
    {
        return WebMessageRoute::Ignore;
    }
    if is_portal || is_portal_bridge_handler(handler) {
        let Some(pinned) = portal_origin else {
            return WebMessageRoute::Ignore;
        };
        if !is_allowed_portal_origin(pinned, source_url) {
            return WebMessageRoute::Ignore;
        }
    }
    let payload = match parsed {
        serde_json::Value::Object(_) => raw_json.to_owned(),
        serde_json::Value::String(s)
            if !s.is_empty() && s.len() <= MAX_BRIDGE_PAYLOAD_BYTES && !s.contains('\0') =>
        {
            s
        }
        _ => return WebMessageRoute::Ignore,
    };
    WebMessageRoute::Bridge {
        handler: handler.clone(),
        payload,
    }
}

/// Returns `true` for Wings-reserved `Ctrl+<key>` chords forwarded to the parent GPUI `HWND`.
/// Leaves editing/find (`Ctrl+C/V/X/A/Z/Y/F`), `Escape`, and AltGr (`Ctrl+Alt`) to WebView2.
/// Used until the app publishes its shortcuts through [`crate::accelerators`].
pub(super) fn should_forward_accelerator(vk: u32, ctrl: bool, alt: bool, _shift: bool) -> bool {
    ctrl && !alt
        && matches!(
            vk,
            0x31..=0x39 | 0x42 | 0x4B | 0x4E | 0x50 | 0x51 | 0x54 | 0x57 | VK_OEM_COMMA
        )
}

/// Maps a raw `COREWEBVIEW2_PERMISSION_KIND` discriminant to a policy permission name.
pub(super) fn permission_name(kind: i32) -> &'static str {
    match kind {
        1 => "audioCapture",
        2 => "videoCapture",
        3 => "geolocation",
        4 => "notifications",
        5 => "sensors",
        6 => "clipboard-read",
        7 => "multiple-automatic-downloads",
        8 => "file-read-write",
        9 => "autoplay",
        10 => "local-fonts",
        11 => "midiSysex",
        12 => "window-management",
        _ => "unknown",
    }
}

/// Returns `true` for `COREWEBVIEW2_PROCESS_FAILED_KIND` values that terminate the main page.
pub(super) fn is_renderer_crash(kind: i32) -> bool {
    matches!(kind, 0 | 1)
}

/// Converts a WebView2 `NavigationId` (`u64`) into a non-zero `usize` key for `HostNavTracker`.
pub(super) fn nav_key(nav_id: u64) -> usize {
    let raw = nav_id as usize;
    if raw == 0 { 1 } else { raw }
}

/// Unwraps WebView2's `ExecuteScript` JSON return string to match `WKWebView` string semantics.
pub(super) fn decode_script_result(json: String) -> String {
    match serde_json::from_str::<serde_json::Value>(&json) {
        Ok(serde_json::Value::Null) => String::new(),
        Ok(serde_json::Value::String(s)) => s,
        _ => json,
    }
}

#[cfg(target_os = "windows")]
mod win {
    use std::rc::Rc;
    use std::time::Instant;

    use ::windows_core::{BOOL, Interface, PWSTR};
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_NAVIGATION_KIND_RELOAD, COREWEBVIEW2_PERMISSION_STATE_ALLOW,
        COREWEBVIEW2_PERMISSION_STATE_DENY, ICoreWebView2, ICoreWebView2_4,
        ICoreWebView2ContentLoadingEventArgs, ICoreWebView2Controller, ICoreWebView2Environment,
        ICoreWebView2NavigationCompletedEventArgs, ICoreWebView2NavigationStartingEventArgs,
        ICoreWebView2NavigationStartingEventArgs3, ICoreWebView2NewWindowRequestedEventArgs,
        ICoreWebView2PermissionRequestedEventArgs, ICoreWebView2ProcessFailedEventArgs,
        ICoreWebView2WebMessageReceivedEventArgs,
    };
    use webview2_com::{
        AcceleratorKeyPressedEventHandler, ContentLoadingEventHandler,
        DocumentTitleChangedEventHandler, DownloadStartingEventHandler, HistoryChangedEventHandler,
        NavigationCompletedEventHandler, NavigationStartingEventHandler,
        NewWindowRequestedEventHandler, PermissionRequestedEventHandler, ProcessFailedEventHandler,
        SourceChangedEventHandler, WebMessageReceivedEventHandler,
        WebResourceRequestedEventHandler, take_pwstr,
    };

    use super::{
        NewWindowAction, WebMessageRoute, decide_new_window, is_allowed_portal_origin,
        is_http_or_https, is_renderer_crash, nav_key, permission_name, route_web_message,
    };
    use crate::events::{
        BrowserEvent, NavState, inline_preview_nav_block_reason, is_inline_preview_blank_url,
    };
    use crate::policy::{self, NavDecision, NavRequest};
    use crate::windows::{Shared, dialogs, guarded, inline_preview, scheme};

    /// Event registration tokens revoked in strict order before `controller.Close()`.
    #[derive(Default)]
    pub(in crate::windows) struct EventTokens([Option<i64>; 14]);

    impl EventTokens {
        pub(in crate::windows) fn revoke_all(
            self,
            controller: &ICoreWebView2Controller,
            wv: &ICoreWebView2,
        ) {
            macro_rules! rm {
                ($obj:expr, $m:ident, $i:expr) => {
                    if let Some(t) = self.0[$i] {
                        let _ = $obj.$m(t);
                    }
                };
            }
            // SAFETY: `controller` and `wv` are live COM interfaces on the STA UI thread;
            // each token was returned by the matching `add_*` call on this instance.
            unsafe {
                rm!(controller, remove_AcceleratorKeyPressed, 13);
                if let Ok(wv4) = wv.cast::<ICoreWebView2_4>() {
                    rm!(wv4, remove_DownloadStarting, 12);
                }
                rm!(wv, remove_NavigationStarting, 0);
                rm!(wv, remove_FrameNavigationStarting, 1);
                rm!(wv, remove_ContentLoading, 2);
                rm!(wv, remove_NavigationCompleted, 3);
                rm!(wv, remove_SourceChanged, 4);
                rm!(wv, remove_DocumentTitleChanged, 5);
                rm!(wv, remove_HistoryChanged, 6);
                rm!(wv, remove_NewWindowRequested, 7);
                rm!(wv, remove_PermissionRequested, 8);
                rm!(wv, remove_WebResourceRequested, 9);
                rm!(wv, remove_WebMessageReceived, 10);
                rm!(wv, remove_ProcessFailed, 11);
            }
        }
    }

    fn reg(f: impl FnOnce(&mut i64) -> ::windows_core::Result<()>) -> Option<i64> {
        let mut tok = 0i64;
        f(&mut tok).ok().map(|()| tok)
    }

    pub(in crate::windows) fn read_nav_state(shared: &Shared, wv: &ICoreWebView2) -> NavState {
        let prev = shared.nav.borrow().clone();
        // SAFETY: `wv` is live on the STA UI thread; `PWSTR`s are freed via `take_pwstr`.
        let (raw_url, title, can_back, can_fwd) = unsafe {
            let (mut u, mut t, mut b, mut f) = (PWSTR::null(), PWSTR::null(), BOOL(0), BOOL(0));
            let url = wv.Source(&mut u).ok().map(|()| take_pwstr(u));
            let title = wv.DocumentTitle(&mut t).ok().map(|()| take_pwstr(t));
            let back = wv.CanGoBack(&mut b).is_ok() && b.as_bool();
            let fwd = wv.CanGoForward(&mut f).is_ok() && f.as_bool();
            (
                url.unwrap_or_default(),
                title.unwrap_or_default(),
                back,
                fwd,
            )
        };
        NavState {
            url: shared.gate.borrow().display_url(&raw_url),
            title,
            can_go_back: can_back,
            can_go_forward: can_fwd,
            loading: prev.loading,
            progress: prev.progress,
        }
    }

    pub(in crate::windows) fn attach_handlers(
        shared: &Rc<Shared>,
        env: &ICoreWebView2Environment,
        controller: &ICoreWebView2Controller,
        wv: &ICoreWebView2,
    ) -> EventTokens {
        macro_rules! on_ev {
            ($ty:ident, |$s:ident, $a:pat_param, $b:pat_param| $body:expr) => {{
                let $s = Rc::clone(shared);
                $ty::create(Box::new(move |$a, $b| {
                    guarded(|| $body);
                    Ok(())
                }))
            }};
        }
        let h0 = on_ev!(
            NavigationStartingEventHandler,
            |s, _, a| if let Some(a) = a {
                on_navigation_starting(&s, &a, true);
            }
        );
        let h1 = on_ev!(
            NavigationStartingEventHandler,
            |s, _, a| if let Some(a) = a {
                on_navigation_starting(&s, &a, false);
            }
        );
        let h2 = on_ev!(
            ContentLoadingEventHandler,
            |s, w, a| if let (Some(w), Some(a)) = (w, a) {
                on_content_loading(&s, &w, &a);
            }
        );
        let h3 = on_ev!(
            NavigationCompletedEventHandler,
            |s, w, a| if let (Some(w), Some(a)) = (w, a) {
                on_navigation_completed(&s, &w, &a);
            }
        );
        let h4 = on_ev!(SourceChangedEventHandler, |s, w, _| if let Some(w) = w {
            s.refresh_nav(&w);
        });
        let h5 = on_ev!(
            DocumentTitleChangedEventHandler,
            |s, w, _| if let Some(w) = w {
                s.refresh_nav(&w);
            }
        );
        let h6 = on_ev!(HistoryChangedEventHandler, |s, w, _| if let Some(w) = w {
            s.refresh_nav(&w);
        });
        let h7 = on_ev!(
            NewWindowRequestedEventHandler,
            |s, _, a| if let Some(a) = a {
                on_new_window(&s, &a);
            }
        );
        let h8 = on_ev!(
            PermissionRequestedEventHandler,
            |s, _, a| if let Some(a) = a {
                on_permission_requested(&s, &a);
            }
        );
        let env_c = env.clone();
        let h9 = on_ev!(
            WebResourceRequestedEventHandler,
            |s, _, a| if let Some(a) = a {
                scheme::handle_web_resource_requested(&s, &env_c, &a);
            }
        );
        let h10 = on_ev!(
            WebMessageReceivedEventHandler,
            |s, _, a| if let Some(a) = a {
                on_web_message(&s, &a);
            }
        );
        let h11 = on_ev!(ProcessFailedEventHandler, |s, _, a| if let Some(a) = a {
            on_process_failed(&s, &a);
        });
        let h12 = on_ev!(DownloadStartingEventHandler, |s, _, a| if let Some(a) = a {
            if s.is_inline_preview {
                inline_preview::cancel_inline_download(&a);
            } else {
                dialogs::on_download_starting(&s, &a);
            }
        });
        let h13 = on_ev!(
            AcceleratorKeyPressedEventHandler,
            |s, _, a| if let Some(a) = a {
                inline_preview::on_accelerator_key(&s, &a);
            }
        );
        let wv4 = wv.cast::<ICoreWebView2_4>().ok();
        // SAFETY: `wv`, `wv4`, `controller`, and all handlers are live COM interfaces on the STA thread.
        unsafe {
            EventTokens([
                reg(|t| wv.add_NavigationStarting(&h0, t)),
                reg(|t| wv.add_FrameNavigationStarting(&h1, t)),
                reg(|t| wv.add_ContentLoading(&h2, t)),
                reg(|t| wv.add_NavigationCompleted(&h3, t)),
                reg(|t| wv.add_SourceChanged(&h4, t)),
                reg(|t| wv.add_DocumentTitleChanged(&h5, t)),
                reg(|t| wv.add_HistoryChanged(&h6, t)),
                reg(|t| wv.add_NewWindowRequested(&h7, t)),
                reg(|t| wv.add_PermissionRequested(&h8, t)),
                shared
                    .allow_local_file_scheme
                    .then(|| reg(|t| wv.add_WebResourceRequested(&h9, t)))
                    .flatten(),
                reg(|t| wv.add_WebMessageReceived(&h10, t)),
                reg(|t| wv.add_ProcessFailed(&h11, t)),
                wv4.as_ref()
                    .and_then(|v| reg(|t| v.add_DownloadStarting(&h12, t))),
                reg(|t| controller.add_AcceleratorKeyPressed(&h13, t)),
            ])
        }
    }

    fn on_navigation_starting(
        shared: &Rc<Shared>,
        args: &ICoreWebView2NavigationStartingEventArgs,
        main_frame: bool,
    ) {
        if shared.closed.get() {
            // SAFETY: `args` is live during `NavigationStarting`.
            let _ = unsafe { args.SetCancel(true) };
            return;
        }
        // SAFETY: `args` is live on the STA UI thread; `raw_uri` is freed via `take_pwstr`.
        let (url, is_redir, is_user, nav_id, is_reload) = unsafe {
            let mut raw_uri = PWSTR::null();
            if args.Uri(&mut raw_uri).is_err() {
                let _ = args.SetCancel(true);
                return;
            }
            let (mut redir, mut user, mut nav_id) = (BOOL(0), BOOL(0), 0u64);
            let is_redir = args.IsRedirected(&mut redir).is_ok() && redir.as_bool();
            let is_user = args.IsUserInitiated(&mut user).is_ok() && user.as_bool();
            let _ = args.NavigationId(&mut nav_id);
            let is_reload = args
                .cast::<ICoreWebView2NavigationStartingEventArgs3>()
                .ok()
                .is_some_and(|a3| {
                    let mut kind = Default::default();
                    a3.NavigationKind(&mut kind).is_ok()
                        && kind == COREWEBVIEW2_NAVIGATION_KIND_RELOAD
                });
            (take_pwstr(raw_uri), is_redir, is_user, nav_id, is_reload)
        };
        // NavigateToString reports the shell as a data URL at NavigationStarting,
        // then commits it as about:blank. Match only our exact pending document.
        let url = if main_frame
            && shared.is_inline_preview
            && let Some(expected) = shared.pending_html.take()
            && !is_redir
            && !is_user
            && let Some((header, body)) = url.split_once(',')
            && header.eq_ignore_ascii_case("data:text/html;charset=utf-8;base64")
            && body == expected
        {
            "about:blank".to_owned()
        } else {
            url
        };
        let key = nav_key(nav_id);
        if main_frame && is_redir {
            policy::handle_server_redirect(&mut shared.host_nav.borrow_mut(), key, &url, || {
                shared.bump_host_generation();
            });
        }
        let now = Instant::now();
        let consumed = {
            let mut hn = shared.host_nav.borrow_mut();
            main_frame && hn.tainted_nav_ptrs.is_empty() && hn.matches_host_load_cap(&url, now)
        };
        let from_host = policy::from_host_for_action(consumed, false);
        let chain_tainted = {
            let hn = shared.host_nav.borrow();
            if consumed {
                !hn.tainted_nav_ptrs.is_empty()
            } else {
                hn.is_chain_tainted(&hn.committed_url, from_host)
            }
        };
        let gate = shared.gate.borrow().clone();
        let req = NavRequest {
            url: &url,
            main_frame,
            from_host,
            download: false,
        };
        let decision = policy::apply_blocked_origin(
            policy::resolve_target_decision(
                policy::decide_navigation_in_chain(
                    &req,
                    &gate,
                    &shared.host.file_scope,
                    chain_tainted,
                ),
                Some(main_frame),
            ),
            shared.host.blocks_navigation(&url),
        );
        let cancel = || {
            // SAFETY: `args` is live during `NavigationStarting`.
            let _ = unsafe { args.SetCancel(true) };
        };
        if shared.is_inline_preview && main_frame && !is_inline_preview_blank_url(&url) {
            shared.host_nav.borrow_mut().decide_non_allow(from_host);
            cancel();
            shared.emit(BrowserEvent::NavigationBlocked {
                url: policy::describe_denied_url(&url),
                reason: inline_preview_nav_block_reason(&url),
                kind: policy::NavBlockKind::NavigationDenied,
            });
            return;
        }
        if shared.is_portal && main_frame && is_http_or_https(&url) {
            let pinned = shared.portal_origin.borrow().clone();
            if pinned
                .as_deref()
                .is_none_or(|o| !is_allowed_portal_origin(o, &url))
            {
                shared.host_nav.borrow_mut().decide_non_allow(from_host);
                cancel();
                let trimmed = url.trim();
                if pinned.is_some() && !is_redir && is_user && policy::admit_external_url(trimmed) {
                    shared.open_external(trimmed);
                    shared.emit(BrowserEvent::OpenedExternally {
                        url: trimmed.to_owned(),
                    });
                } else {
                    shared.emit(BrowserEvent::NavigationBlocked {
                        url: gate.display_url(&url),
                        reason: policy::NavBlock::ExternalProtocol,
                        kind: policy::NavBlockKind::NavigationDenied,
                    });
                }
                return;
            }
        }
        match decision {
            NavDecision::Allow => {
                let (allowed, before) = {
                    let mut hn = shared.host_nav.borrow_mut();
                    let before = hn.committed_url.clone();
                    let ok = hn.decide_allow(
                        &url,
                        Some(main_frame),
                        from_host,
                        consumed,
                        is_reload,
                        now,
                    );
                    if ok && consumed {
                        hn.finish_load_request(key);
                        hn.did_start_provisional(key);
                    }
                    (ok, before)
                };
                if !allowed {
                    cancel();
                    return;
                }
                if policy::should_bump_host_generation_on_allow(
                    &before,
                    &url,
                    Some(main_frame),
                    consumed,
                    is_reload,
                ) {
                    shared.bump_host_generation();
                }
                if main_frame {
                    let mut nav = shared.nav.borrow_mut();
                    (nav.loading, nav.progress) = (true, 0.1);
                    drop(nav);
                    shared.emit(BrowserEvent::NavStateChanged);
                }
            }
            NavDecision::Download => {
                shared.host_nav.borrow_mut().decide_non_allow(from_host);
                if shared.is_inline_preview {
                    cancel();
                }
            }
            NavDecision::Block(reason) => {
                let is_r = policy::handle_blocked_nav_action(
                    &mut shared.host_nav.borrow_mut(),
                    main_frame,
                    from_host,
                    &reason,
                );
                cancel();
                shared.emit(BrowserEvent::NavigationBlocked {
                    url: gate.display_url(&url),
                    kind: policy::nav_block_kind(&reason, main_frame, is_r, chain_tainted),
                    reason,
                });
            }
            NavDecision::LoadFile {
                path,
                read_access,
                suffix,
            } => {
                cancel();
                if !shared.allow_local_file_scheme {
                    shared.host_nav.borrow_mut().decide_non_allow(from_host);
                    shared.emit(BrowserEvent::NavigationBlocked {
                        url: policy::describe_denied_url(&url),
                        reason: policy::NavBlock::FileNotAllowed,
                        kind: policy::NavBlockKind::NavigationDenied,
                    });
                } else if main_frame {
                    shared.schedule_deferred_file_load(path, read_access, suffix);
                } else {
                    shared.emit(BrowserEvent::PopupDenied {
                        origin: policy::describe_denied_url(&url),
                    });
                }
            }
        }
    }

    fn on_content_loading(
        shared: &Shared,
        wv: &ICoreWebView2,
        args: &ICoreWebView2ContentLoadingEventArgs,
    ) {
        if shared.closed.get() {
            return;
        }
        // SAFETY: `args` and `wv` are live on the STA UI thread; `raw` is freed via `take_pwstr`.
        let (nav_id, url) = unsafe {
            let (mut id, mut raw) = (0u64, PWSTR::null());
            let _ = args.NavigationId(&mut id);
            let url = wv.Source(&mut raw).ok().map(|()| take_pwstr(raw));
            (id, url.unwrap_or_default())
        };
        let stored = policy::strip_capability_param(&url);
        shared.bump_host_generation();
        shared
            .gate
            .borrow_mut()
            .did_navigate(&stored, &shared.host.file_scope);
        shared
            .host_nav
            .borrow_mut()
            .did_commit_for(nav_key(nav_id), stored);
        shared.refresh_nav(wv);
    }

    fn on_navigation_completed(
        shared: &Shared,
        wv: &ICoreWebView2,
        args: &ICoreWebView2NavigationCompletedEventArgs,
    ) {
        if shared.closed.get() {
            return;
        }
        // SAFETY: `args` is live during `NavigationCompleted`.
        let (ok, nav_id) = unsafe {
            let (mut s, mut id) = (BOOL(0), 0u64);
            let ok = args.IsSuccess(&mut s).is_ok() && s.as_bool();
            let _ = args.NavigationId(&mut id);
            (ok, id)
        };
        let key = nav_key(nav_id);
        if ok {
            shared.host_nav.borrow_mut().did_finish(key, Instant::now());
        } else {
            shared.host_nav.borrow_mut().did_fail(key);
        }
        let mut nav = read_nav_state(shared, wv);
        (nav.loading, nav.progress) = (false, if ok { 1.0 } else { 0.0 });
        *shared.nav.borrow_mut() = nav;
        shared.emit(BrowserEvent::NavStateChanged);
    }

    fn on_new_window(shared: &Shared, args: &ICoreWebView2NewWindowRequestedEventArgs) {
        // SAFETY: `args` is live during `NewWindowRequested`; always mark handled first to deny popups.
        let (uri, is_user) = unsafe {
            let _ = args.SetHandled(true);
            let mut raw = PWSTR::null();
            let uri = args
                .Uri(&mut raw)
                .ok()
                .map(|()| take_pwstr(raw))
                .unwrap_or_default();
            let mut user = BOOL(0);
            let is_user = args.IsUserInitiated(&mut user).is_ok() && user.as_bool();
            (uri, is_user)
        };
        if shared.closed.get() {
            return;
        }
        if shared.is_inline_preview {
            shared.emit(BrowserEvent::PopupDenied {
                origin: policy::describe_denied_url(&uri),
            });
            return;
        }
        match decide_new_window(&uri, is_user) {
            NewWindowAction::OpenExternal(url) => {
                shared.open_external(&url);
                shared.emit(BrowserEvent::OpenedExternally { url });
            }
            NewWindowAction::DenyPopup { origin } => {
                shared.emit(BrowserEvent::PopupDenied { origin });
            }
        }
    }

    fn on_permission_requested(shared: &Shared, args: &ICoreWebView2PermissionRequestedEventArgs) {
        // SAFETY: `args` is live during `PermissionRequested`.
        let (kind, uri) = unsafe {
            let mut k = Default::default();
            let kind = args.PermissionKind(&mut k).map(|()| k.0).unwrap_or(0);
            let mut raw = PWSTR::null();
            let uri = args.Uri(&mut raw).ok().map(|()| take_pwstr(raw));
            (kind, uri)
        };
        let name = permission_name(kind);
        let origin_ok = shared.portal_origin.borrow().as_deref().is_some_and(|p| {
            uri.as_deref()
                .is_some_and(|u| is_allowed_portal_origin(p, u))
        });
        let allowed = policy::is_permission_allowed_for_view(
            shared.is_portal,
            shared.is_inline_preview,
            origin_ok,
            name,
        );
        let state = if allowed {
            COREWEBVIEW2_PERMISSION_STATE_ALLOW
        } else {
            COREWEBVIEW2_PERMISSION_STATE_DENY
        };
        // SAFETY: `args` is live during `PermissionRequested`.
        let _ = unsafe { args.SetState(state) };
        shared.emit(BrowserEvent::Permission {
            permission: name.to_owned(),
            allowed,
        });
    }

    fn on_web_message(shared: &Shared, args: &ICoreWebView2WebMessageReceivedEventArgs) {
        if shared.closed.get() {
            return;
        }
        // SAFETY: `args` is live during `WebMessageReceived`; `WebMessageAsJson` handles JS objects.
        let (raw_json, source) = unsafe {
            let (mut raw, mut src) = (PWSTR::null(), PWSTR::null());
            if args.WebMessageAsJson(&mut raw).is_err() {
                return;
            }
            let source = args.Source(&mut src).ok().map(|()| take_pwstr(src));
            (take_pwstr(raw), source.unwrap_or_default())
        };
        let pinned = shared.portal_origin.borrow().clone();
        if let WebMessageRoute::Bridge { handler, payload } = route_web_message(
            &raw_json,
            &source,
            shared.is_portal,
            pinned.as_deref(),
            &shared.bridge_handlers,
        ) {
            shared.emit(BrowserEvent::BridgeMessage { handler, payload });
        }
    }

    fn on_process_failed(shared: &Shared, args: &ICoreWebView2ProcessFailedEventArgs) {
        // SAFETY: `args` is live during `ProcessFailed`.
        let kind = unsafe {
            let mut k = Default::default();
            args.ProcessFailedKind(&mut k).map(|()| k.0).unwrap_or(0)
        };
        if is_renderer_crash(kind) {
            shared.bump_host_generation();
            shared.gate.borrow_mut().clear_pin();
            shared.host_nav.borrow_mut().web_content_terminated();
            shared.emit(BrowserEvent::NavStateChanged);
        }
    }
}

#[cfg(target_os = "windows")]
pub(super) use win::{EventTokens, attach_handlers, read_nav_state};
