//! `WKNavigationDelegate` action-policy decision and deferred re-pin runner.

use std::ffi::c_void;
use std::path::PathBuf;
use std::rc::Rc;

use block2::Block;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Sel};
use objc2::{msg_send, sel};

use super::ffi::*;
use crate::events::BrowserEvent;
use crate::policy::{self, NavDecision, NavRequest};

pub(super) extern "C" fn decide_action(
    this: &AnyObject,
    _: Sel,
    web_view: *mut AnyObject,
    action: *mut AnyObject,
    handler: &Block<dyn Fn(isize)>,
) {
    decide_guarded(handler, NAV_CANCEL, |answer| {
        // SAFETY: `this` is a `WingsBrowserDelegate` instance invoked by WebKit/KVO on the main thread.
        let Some(s) = (unsafe { shared(this) }) else {
            answer(NAV_CANCEL);
            return;
        };
        // SAFETY: Objective-C argument pointer is provided live by WebKit for the duration of this main-thread delegate callback.
        unsafe {
            let request: *mut AnyObject = msg_send![action, request];
            let url_obj: *mut AnyObject = msg_send![request, URL];
            let url = url_string(url_obj);
            let target: *mut AnyObject = msg_send![action, targetFrame];
            // No target frame: a `_blank` link or `window.open` popup; judged as
            // a main frame, then cancelled directly with `NAV_CANCEL` and
            // `PopupDenied` (`createWebView…` still returns `nil` as backup).
            let target_is_main = if target.is_null() {
                None
            } else {
                let m: Bool = msg_send![target, isMainFrame];
                Some(m.as_bool())
            };
            let main_frame = target_is_main.unwrap_or(true);
            let nav_type: isize = msg_send![action, navigationType];
            let download = responds(action, sel!(shouldPerformDownload)) && {
                let d: Bool = msg_send![action, shouldPerformDownload];
                d.as_bool()
            };
            let source_url = {
                let src: *mut AnyObject = msg_send![action, sourceFrame];
                if src.is_null() {
                    String::new()
                } else {
                    let sreq: *mut AnyObject = msg_send![src, request];
                    if sreq.is_null() {
                        String::new()
                    } else {
                        let su: *mut AnyObject = msg_send![sreq, URL];
                        url_string(su)
                    }
                }
            };
            let target_prev_url: Option<String> =
                if target_is_main == Some(false) && !target.is_null() {
                    let treq: *mut AnyObject = msg_send![target, request];
                    if treq.is_null() {
                        None
                    } else {
                        let tu: *mut AnyObject = msg_send![treq, URL];
                        url_opt_string(tu)
                    }
                } else {
                    None
                };
            let now = std::time::Instant::now();
            let consumed_host_load = {
                let mut hn = s.host_nav.borrow_mut();
                target_is_main == Some(true)
                    && !download
                    && hn.tainted_nav_ptrs.is_empty()
                    && hn.matches_host_load_cap(&url, now)
            };
            // Back/forward (2) and reload (3) are page-triggerable
            // (`history.back()`, `location.reload()`), so they are NEVER
            // `from_host` (B1).
            let from_host = policy::from_host_for_action(consumed_host_load, download);
            let chain_tainted = {
                let hn = s.host_nav.borrow();
                if consumed_host_load {
                    !hn.tainted_nav_ptrs.is_empty()
                } else {
                    hn.is_chain_tainted(&source_url, from_host)
                        || policy::subframe_target_prev_opt_taints(
                            target_is_main,
                            target_prev_url.as_deref(),
                        )
                }
            };
            let gate = s.gate.borrow().clone();
            let req = NavRequest {
                url: &url,
                main_frame,
                from_host,
                download,
            };
            let raw_decision = policy::apply_blocked_origin(
                policy::decide_navigation_in_chain(&req, &gate, &s.host.file_scope, chain_tainted),
                s.host.blocks_navigation(&url),
            );
            let decision = policy::resolve_target_decision(raw_decision, target_is_main);
            if trace_enabled() {
                let cur: *mut AnyObject = msg_send![web_view, URL];
                let d_name = match &decision {
                    NavDecision::Allow => "Allow",
                    NavDecision::Download => "Download",
                    NavDecision::Block(_) => "Block",
                    NavDecision::LoadFile { .. } => "LoadFile",
                };
                let d_suf = match &decision {
                    NavDecision::LoadFile { suffix, .. } => suffix.as_str(),
                    _ => "",
                };
                let hn = s.host_nav.borrow();
                trace_msg(format!(
                    "decide_action main={main_frame} target={target_is_main:?} type={nav_type} dl={download} from_host={from_host} tainted={chain_tainted} dec={d_name} suf={} has_frag={} url={} cur={} committed={} pend={} loads={} host_nav={}",
                    policy::redact_trace_suffix(d_suf),
                    url.contains('#'),
                    trace_url(&url),
                    trace_url(&url_string(cur)),
                    trace_url(&hn.committed_url),
                    trace_opt_url(hn.approval.pending()),
                    hn.host_loads.len(),
                    hn.host_nav_in_flight,
                ));
            }
            if s.is_inline_preview {
                if target_is_main.is_none() {
                    s.host_nav.borrow_mut().decide_non_allow(from_host);
                    s.sync_retained_navs();
                    answer(NAV_CANCEL);
                    s.emit(BrowserEvent::PopupDenied {
                        origin: policy::describe_denied_url(&url),
                    });
                    return;
                }
                if download
                    || (target_is_main == Some(true)
                        && !crate::events::is_inline_preview_blank_url(&url))
                {
                    s.host_nav.borrow_mut().decide_non_allow(from_host);
                    s.sync_retained_navs();
                    answer(NAV_CANCEL);
                    s.emit(BrowserEvent::NavigationBlocked {
                        url: policy::describe_denied_url(&url),
                        reason: crate::events::inline_preview_nav_block_reason(&url),
                        kind: policy::NavBlockKind::NavigationDenied,
                    });
                    return;
                }
            }
            if s.is_portal && target_is_main == Some(true) && is_http_or_https(&url) {
                let pinned = s.portal_origin.borrow().clone();
                if pinned
                    .as_deref()
                    .is_none_or(|origin| !is_allowed_portal_origin(origin, &url))
                {
                    let is_server_redirect = s.host_nav.borrow().has_pending_server_redirect();
                    s.host_nav.borrow_mut().decide_non_allow(from_host);
                    s.sync_retained_navs();
                    answer(NAV_CANCEL);
                    let trimmed = url.trim();
                    if pinned.is_some()
                        && !download
                        && !is_server_redirect
                        && nav_type == NAV_TYPE_LINK_ACTIVATED
                        && policy::admit_external_url(trimmed)
                        && is_valid_external_url(trimmed)
                    {
                        let external = trimmed.to_string();
                        s.open_external(&external);
                        s.emit(BrowserEvent::OpenedExternally { url: external });
                    } else {
                        s.emit(BrowserEvent::NavigationBlocked {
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
                    // Cancel popups (`targetFrame == nil`) directly here instead
                    // of returning `NAV_ALLOW` and relying only on `createWebView…`.
                    // Subframes (`target_is_main == Some(false)`) remain governed
                    // by `policy::decide_navigation_in_chain` so in-scope iframes load.
                    if target_is_main.is_none() {
                        s.host_nav.borrow_mut().decide_non_allow(from_host);
                        s.sync_retained_navs();
                        answer(NAV_CANCEL);
                        s.emit(BrowserEvent::PopupDenied {
                            origin: policy::describe_denied_url(&url),
                        });
                        return;
                    }
                    let is_reload = nav_type == NAV_TYPE_RELOAD;
                    let (allowed, committed_before) = {
                        let mut hn = s.host_nav.borrow_mut();
                        let committed_before = hn.committed_url.clone();
                        let allowed = hn.decide_allow(
                            &url,
                            target_is_main,
                            from_host,
                            consumed_host_load,
                            is_reload,
                            now,
                        );
                        (allowed, committed_before)
                    };
                    s.sync_retained_navs();
                    if !allowed {
                        if trace_enabled() {
                            let hn = s.host_nav.borrow();
                            trace_msg(format!(
                                "cancel_frag_during_host_load pend={} committed={} url={}",
                                trace_opt_url(hn.approval.pending()),
                                trace_url(&hn.committed_url),
                                trace_url(&url),
                            ));
                        }
                        answer(NAV_CANCEL);
                        return;
                    }
                    if policy::should_bump_host_generation_on_allow(
                        &committed_before,
                        &url,
                        target_is_main,
                        consumed_host_load,
                        is_reload,
                    ) {
                        s.bump_host_generation();
                    }
                    if trace_enabled() && policy::records_document_approval(&url, target_is_main) {
                        let hn = s.host_nav.borrow();
                        trace_msg(format!(
                            "approve pend_after={} is_reload={is_reload} committed={}",
                            trace_opt_url(hn.approval.pending()),
                            trace_url(&hn.committed_url),
                        ));
                    }
                    answer(NAV_ALLOW)
                }
                NavDecision::Download => {
                    s.host_nav.borrow_mut().decide_non_allow(from_host);
                    s.sync_retained_navs();
                    answer(if s.is_inline_preview {
                        NAV_CANCEL
                    } else {
                        NAV_DOWNLOAD
                    })
                }
                NavDecision::Block(reason) => {
                    let is_server_redirect = policy::handle_blocked_nav_action(
                        &mut s.host_nav.borrow_mut(),
                        main_frame,
                        from_host,
                        &reason,
                    );
                    s.sync_retained_navs();
                    answer(NAV_CANCEL);
                    if target_is_main.is_none() && reason == policy::NavBlock::FileNotAllowed {
                        // Denied `_blank` / `window.open` local file link
                        // (Hermes Desktop (`window-open-policy.ts:46-58`), B4 / A5).
                        s.emit(BrowserEvent::PopupDenied {
                            origin: policy::describe_denied_url(&url),
                        });
                    } else {
                        let kind = policy::nav_block_kind(
                            &reason,
                            main_frame,
                            is_server_redirect,
                            chain_tainted,
                        );
                        s.emit(BrowserEvent::NavigationBlocked {
                            url: gate.display_url(&url),
                            reason,
                            kind,
                        });
                    }
                }
                NavDecision::LoadFile {
                    path,
                    read_access,
                    suffix,
                } => {
                    answer(NAV_CANCEL);
                    if !s.allow_local_file_scheme {
                        s.host_nav.borrow_mut().decide_non_allow(from_host);
                        s.sync_retained_navs();
                        s.emit(BrowserEvent::NavigationBlocked {
                            url: policy::describe_denied_url(&url),
                            reason: policy::NavBlock::FileNotAllowed,
                            kind: policy::NavBlockKind::NavigationDenied,
                        });
                        return;
                    }
                    // Defense in depth: never navigate the current tab for a
                    // new-window request (B4 / A5).
                    if target_is_main != Some(true) {
                        s.emit(BrowserEvent::PopupDenied {
                            origin: policy::describe_denied_url(&url),
                        });
                        return;
                    }
                    // A load started inside the decision handler is dropped with the
                    // cancelled navigation, so start it on the next main-queue turn.
                    let view: Option<Retained<AnyObject>> = Retained::retain(web_view);
                    if let Some(view) = view {
                        s.bump_host_generation();
                        let generation = s.host_generation.get();
                        let job = Box::new(DeferredFileLoad {
                            view,
                            shared: s.clone(),
                            path,
                            read_access,
                            suffix,
                            generation,
                        });
                        dispatch_async_f(
                            &raw const _dispatch_main_q,
                            Box::into_raw(job).cast(),
                            run_deferred_file_load,
                        );
                    }
                }
            }
        }
    });
}

struct DeferredFileLoad {
    view: Retained<AnyObject>,
    shared: Rc<Shared>,
    path: PathBuf,
    read_access: PathBuf,
    /// The link's `?query#fragment` ([`policy::url_suffix`]).
    suffix: String,
    /// The host generation when the page asked; a newer event wins (H1).
    generation: u64,
}

extern "C" fn run_deferred_file_load(ctx: *mut c_void) {
    // SAFETY: `ctx` is the `Box<DeferredFileLoad>` leaked in `decide_action`;
    // the main queue runs it exactly once, on the main thread.
    let job = unsafe { Box::from_raw(ctx.cast::<DeferredFileLoad>()) };
    guarded(|| {
        // The view may have been torn down in between (its delegate cleared),
        // or a newer navigation/redirect/commit/termination may have invalidated
        // this queued local load (H1).
        // SAFETY: `job.view` is a retained `WKWebView` queried on the main thread.
        let delegate: *mut AnyObject = unsafe { msg_send![&*job.view, navigationDelegate] };
        if delegate.is_null() {
            return;
        }
        let allowed = {
            let hn = job.shared.host_nav.borrow();
            let gate = job.shared.gate.borrow();
            policy::can_run_deferred_file_load(
                &hn,
                job.generation,
                job.shared.host_generation.get(),
                &gate,
                &job.path,
                &job.read_access,
                &job.shared.host.file_scope,
            )
        };
        if !allowed {
            return;
        }
        job.shared.bump_host_generation();
        let _ = job.shared.load_preview(
            Retained::as_ptr(&job.view) as *mut _,
            &job.path,
            &job.suffix,
        );
    });
}

/// Matches `backend::validate_external_url` for a trimmed candidate so
/// `OpenedExternally` is emitted only when `BrowserHost::system` accepts it.
fn is_valid_external_url(url: &str) -> bool {
    if url.is_empty() || url.chars().any(char::is_control) {
        return false;
    }
    let has_http_prefix = url
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || url
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    has_http_prefix
        && url::Url::parse(url)
            .is_ok_and(|parsed| matches!(parsed.scheme(), "http" | "https") && parsed.has_host())
}

#[cfg(test)]
mod tests {
    use super::is_valid_external_url;

    #[test]
    fn valid_external_url_matches_backend_contract() {
        for good in [
            "http://example.com",
            "https://example.com/docs?a=1&b=2",
            "HTTPS://Example.COM/path",
        ] {
            assert!(is_valid_external_url(good), "expected accept for {good:?}");
        }
        for bad in [
            "",
            "-a Calculator",
            "http:example.com",
            "http://",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://example.com/\0foo",
            "https://example.com/\nfoo",
            "https://example.com/\rfoo",
            "https://example.com/\tfoo",
            "https://example.com/\x1b",
            "https://example.com/\x7f",
            "https://example.com/\u{0085}",
        ] {
            assert!(!is_valid_external_url(bad), "expected reject for {bad:?}");
        }
    }
}
