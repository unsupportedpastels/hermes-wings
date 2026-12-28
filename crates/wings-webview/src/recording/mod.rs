//! Inert recording webview backend for deterministic tests and harnesses.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::backend::{BrowserHost, WebViewBackend, host_load_url};
use crate::events::{
    BrowserEvent, LoadRefused, NavState, WebViewConfig, WebViewInitOptions,
    is_inline_preview_blank_url,
};
use crate::policy::{self, FileGate, FilePin, GuestClick, GuestTarget, NavDecision, NavRequest};

const MAX_RECORDED_CALLS: usize = 4_096;
const MAX_RECORDED_HISTORY: usize = 1_024;
const MAX_SCRIPT_RESULTS: usize = 1_024;

/// Inert test backend running the same [`policy`] decisions as real delegates.
#[derive(Clone)]
pub struct RecordingWebView {
    inner: Arc<Mutex<Recording>>,
    host: BrowserHost,
}

#[derive(Default)]
struct Recording {
    calls: VecDeque<String>,
    history: VecDeque<String>,
    index: usize,
    gate: FileGate,
    title: String,
    loading: bool,
    progress: f64,
    partition: String,
    init_options: WebViewInitOptions,
    last_html: Option<String>,
    script_results: VecDeque<Result<String, String>>,
    inspectable: bool,
    /// Shared host-load tracker (`policy::HostNavTracker`).
    nav: policy::HostNavTracker,
    /// Provisional `webView.URL` prior to `decidePolicyForNavigationAction`.
    provisional_url: Option<String>,
    /// Models dropping `#fragment` from `WKNavigationAction.request.URL` (real WKWebView keeps it).
    strip_fragment_in_action: bool,
    /// Monotonic synthetic `WKNavigation*` pointer counter.
    next_nav_ptr: usize,
    /// Latest host-load `WKNavigation*` pointer.
    last_host_nav_ptr: usize,
    /// Mirrors `Shared::host_generation` in `macos.rs` (bumped on redirects,
    /// commits, terminations, and qualifying allows).
    host_generation: u64,
}

impl Recording {
    fn push_call(&mut self, entry: String) {
        if self.calls.len() >= MAX_RECORDED_CALLS {
            self.calls.pop_front();
        }
        self.calls.push_back(entry);
    }

    fn push_history(&mut self, url: String) {
        if !self.history.is_empty() {
            self.history.truncate(self.index + 1);
        }
        if self.history.len() >= MAX_RECORDED_HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(url);
        self.index = self.history.len() - 1;
    }
}

impl RecordingWebView {
    pub fn new(config: &WebViewConfig, host: BrowserHost) -> Self {
        Self::with_options(config, &WebViewInitOptions::default(), host)
    }

    pub fn with_options(
        config: &WebViewConfig,
        options: &WebViewInitOptions,
        host: BrowserHost,
    ) -> Self {
        let rec = Recording {
            partition: options.resolve_partition(config),
            init_options: options.clone(),
            inspectable: policy::INSPECTABLE_BY_DEFAULT,
            strip_fragment_in_action: false,
            ..Default::default()
        };
        Self {
            inner: Arc::new(Mutex::new(rec)),
            host,
        }
    }

    /// Returns a snapshot of the initialization options captured on creation.
    pub fn init_options(&self) -> WebViewInitOptions {
        self.inner.lock().unwrap().init_options.clone()
    }

    /// Returns the document-start user scripts registered on creation.
    pub fn user_scripts(&self) -> Vec<String> {
        self.inner.lock().unwrap().init_options.user_scripts.clone()
    }

    /// Returns the bridge message handler names registered on creation.
    pub fn bridge_handlers(&self) -> Vec<String> {
        self.inner
            .lock()
            .unwrap()
            .init_options
            .bridge_handlers
            .clone()
    }

    /// Emits a [`BrowserEvent::BridgeMessage`] to the recording host.
    pub fn emit_bridge_message(&self, handler: &str, payload: &str) {
        (self.host.on_event)(&BrowserEvent::BridgeMessage {
            handler: handler.to_string(),
            payload: payload.to_string(),
        });
    }

    pub fn calls(&self) -> Vec<String> {
        self.inner.lock().unwrap().calls.iter().cloned().collect()
    }

    /// Whether the inspector is on (last [`WebViewBackend::set_inspectable`]).
    pub fn inspectable(&self) -> bool {
        self.inner.lock().unwrap().inspectable
    }

    /// The URL the view really holds (`hermes-preview:` for local files).
    pub fn committed_url(&self) -> String {
        let r = self.inner.lock().unwrap();
        r.history.get(r.index).cloned().unwrap_or_default()
    }

    /// The page (or a subresource of it) requests `url`; returns what the
    /// scheme handler serves, `None` for a network error. `main_frame` is a
    /// main-frame navigation the delegate approved.
    /// The body is collected chunk by chunk, as the macOS handler delivers it.
    pub fn simulate_preview_request(
        &self,
        url: &str,
        main_frame: bool,
        range: Option<&str>,
    ) -> Option<policy::PreviewServed> {
        let gate = {
            let r = self.inner.lock().unwrap();
            if !r.init_options.allow_local_file_scheme || r.init_options.ephemeral {
                return None;
            }
            r.gate.clone()
        };
        let response =
            policy::open_preview_response(url, main_frame, range, &gate, &self.host.file_scope)?;
        let body = match response.body {
            policy::PreviewBody::Bytes(bytes) => bytes,
            policy::PreviewBody::File(mut stream) => {
                let mut body = Vec::new();
                while let Some(chunk) = stream.next_chunk().ok()? {
                    body.extend_from_slice(&chunk);
                }
                body
            }
        };
        Some(policy::PreviewServed {
            status: response.status,
            headers: response.headers,
            body,
        })
    }

    fn decide_nav(&self, req: &NavRequest, gate: &FileGate, tainted: bool) -> NavDecision {
        let dec = policy::decide_navigation_in_chain(req, gate, &self.host.file_scope, tainted);
        policy::apply_blocked_origin(dec, self.host.blocks_navigation(req.url))
    }

    /// Commits real file `real` through its pin's `hermes-preview:` URL,
    /// followed by `suffix` (a re-pinning link's `?query#fragment`, or `""`),
    /// running the same host-load -> decide_action -> DocumentApproval ->
    /// scheme-handler pipeline as `macos.rs`.
    fn commit_file(&self, real: &std::path::Path, suffix: &str) -> Result<(), LoadRefused> {
        let url = self.begin_host_file_load(real, suffix)?;
        self.finish_host_file_load(&url)
    }

    /// Starts a host-initiated file load through `decidePolicyForNavigationAction`
    /// and leaves the request waiting in `approval` (so tests can inject a
    /// concurrent fragment navigation before `startURLSchemeTask` arrives).
    pub fn begin_host_file_load(
        &self,
        real: &std::path::Path,
        suffix: &str,
    ) -> Result<String, LoadRefused> {
        self.begin_host_file_load_at(real, suffix, std::time::Instant::now())
    }

    fn begin_host_file_load_at(
        &self,
        real: &std::path::Path,
        suffix: &str,
        now: std::time::Instant,
    ) -> Result<String, LoadRefused> {
        self.begin_host_file_load_with_action_at(real, suffix, now, now)
    }

    fn begin_host_file_load_with_action_at(
        &self,
        real: &std::path::Path,
        suffix: &str,
        begin_at: std::time::Instant,
        action_at: std::time::Instant,
    ) -> Result<String, LoadRefused> {
        let file_url = url::Url::from_file_path(real).map_err(|_| LoadRefused::FileNotAllowed)?;
        let pin = policy::file_pin_for(file_url.as_str(), &self.host.file_scope)
            .ok_or(LoadRefused::FileNotAllowed)?;
        let (url, gate, decision, chain_tainted, is_redir) = {
            let mut r = self.inner.lock().unwrap();
            let base_url = r
                .gate
                .preview_url_with(real, &pin, suffix)
                .ok_or(LoadRefused::FileNotAllowed)?;
            r.next_nav_ptr = if r.next_nav_ptr == 0 {
                0x100
            } else {
                r.next_nav_ptr + 0x10
            };
            let nav_ptr = r.next_nav_ptr;
            r.last_host_nav_ptr = nav_ptr;
            let url = r.nav.begin_host_load_with_cap(&base_url, begin_at);
            r.nav.finish_load_request(nav_ptr);
            r.provisional_url = None;
            let action_url = if r.strip_fragment_in_action {
                url.split_once('#').map(|(u, _)| u).unwrap_or(&url)
            } else {
                &url
            };
            let consumed_host_load = r.nav.tainted_nav_ptrs.is_empty()
                && r.nav.matches_host_load_cap(action_url, action_at);
            let from_host = policy::from_host_for_action(consumed_host_load, false);
            let chain_tainted = if consumed_host_load {
                !r.nav.tainted_nav_ptrs.is_empty()
            } else {
                r.nav.is_chain_tainted("", from_host)
            };
            let gate = r.gate.clone();
            let req = NavRequest {
                url: action_url,
                main_frame: true,
                from_host,
                download: false,
            };
            let raw_decision = self.decide_nav(&req, &gate, chain_tainted);
            let decision = policy::resolve_target_decision(raw_decision, Some(true));
            // Real WKWebView updates `webView.URL` to the provisional target
            // BEFORE calling `decidePolicyForNavigationAction` (`r8diag1` TRACE
            // lines 2, 105, 133, 207, 225, 241, 257, 274, 279).
            let mut is_redir = false;
            if decision == NavDecision::Allow {
                r.provisional_url = Some(url.clone());
                let committed_before = r.nav.committed_url.clone();
                if r.nav.decide_allow(
                    action_url,
                    Some(true),
                    from_host,
                    consumed_host_load,
                    false,
                    action_at,
                ) && policy::should_bump_host_generation_on_allow(
                    &committed_before,
                    action_url,
                    Some(true),
                    consumed_host_load,
                    false,
                ) {
                    r.host_generation = r.host_generation.wrapping_add(1);
                }
            } else if let NavDecision::Block(reason) = &decision {
                is_redir = policy::handle_blocked_nav_action(&mut r.nav, true, from_host, reason);
                r.provisional_url = None;
            } else {
                r.nav.decide_non_allow(from_host);
                r.provisional_url = None;
            }
            (url, gate, decision, chain_tainted, is_redir)
        };
        match decision {
            NavDecision::Allow => Ok(url),
            NavDecision::Block(reason) => {
                let kind = policy::nav_block_kind(&reason, true, is_redir, chain_tainted);
                (self.host.on_event)(&BrowserEvent::NavigationBlocked {
                    url: gate.display_url(&url),
                    reason,
                    kind,
                });
                Err(LoadRefused::FileNotAllowed)
            }
            _ => Err(LoadRefused::FileNotAllowed),
        }
    }

    #[cfg(test)]
    fn simulate_did_start_provisional(&self, nav_ptr: usize) -> bool {
        self.inner
            .lock()
            .unwrap()
            .nav
            .did_start_provisional(nav_ptr)
    }

    #[cfg(test)]
    fn simulate_scheme_task_at(&self, url: &str, now: std::time::Instant) -> bool {
        self.simulate_scheme_task_with_main_doc_at(url, url, now)
    }

    #[cfg(test)]
    fn simulate_scheme_task_with_main_doc_at(
        &self,
        main_doc_url: &str,
        url: &str,
        now: std::time::Instant,
    ) -> bool {
        let mut r = self.inner.lock().unwrap();
        policy::handle_scheme_task_approval(&mut r.nav, main_doc_url, url, now).1
    }

    #[cfg(test)]
    fn simulate_scheme_task_for_at(
        &self,
        nav_ptr: usize,
        url: &str,
        now: std::time::Instant,
    ) -> bool {
        self.simulate_scheme_task_for_with_main_doc_at(nav_ptr, url, url, now)
    }

    #[cfg(test)]
    fn simulate_scheme_task_for_with_main_doc_at(
        &self,
        nav_ptr: usize,
        main_doc_url: &str,
        url: &str,
        now: std::time::Instant,
    ) -> bool {
        let mut r = self.inner.lock().unwrap();
        if r.nav.approval_bound_to_host_nav
            && (nav_ptr == 0 || r.nav.approval_nav_ptr == 0 || nav_ptr != r.nav.approval_nav_ptr)
        {
            return false;
        }
        if r.nav.approval.pending_nav_ptr() != 0 && nav_ptr != r.nav.approval.pending_nav_ptr() {
            return false;
        }
        policy::handle_scheme_task_approval(&mut r.nav, main_doc_url, url, now).1
    }

    #[cfg(test)]
    pub(crate) fn simulate_server_redirect(&self, nav_ptr: usize, url: &str) -> NavDecision {
        let (gate, chain_tainted) = {
            let mut r = self.inner.lock().unwrap();
            let rec = &mut *r;
            policy::handle_server_redirect(&mut rec.nav, nav_ptr, url, || {
                rec.host_generation = rec.host_generation.wrapping_add(1)
            });
            let source_url = rec.nav.committed_url.clone();
            let tainted = rec.nav.is_chain_tainted(&source_url, false);
            (rec.gate.clone(), tainted)
        };
        let req = NavRequest {
            url,
            main_frame: true,
            from_host: false,
            download: false,
        };
        let decision = self.decide_nav(&req, &gate, chain_tainted);
        if let NavDecision::Block(reason) = &decision {
            let is_redir = policy::handle_blocked_nav_action(
                &mut self.inner.lock().unwrap().nav,
                true,
                false,
                reason,
            );
            let kind = policy::nav_block_kind(reason, true, is_redir, chain_tainted);
            (self.host.on_event)(&BrowserEvent::NavigationBlocked {
                url: gate.display_url(url),
                reason: reason.clone(),
                kind,
            });
        }
        decision
    }

    /// Delivers the scheme request for a pending host file load and commits it
    /// only if the scheme handler still sees it as the approved document.
    pub fn finish_host_file_load(&self, url: &str) -> Result<(), LoadRefused> {
        self.finish_host_file_load_at(url, std::time::Instant::now())
    }

    fn finish_host_file_load_at(
        &self,
        url: &str,
        now: std::time::Instant,
    ) -> Result<(), LoadRefused> {
        self.finish_host_file_load_with_main_doc_at(url, url, now)
    }

    fn finish_host_file_load_with_main_doc_at(
        &self,
        main_doc_url: &str,
        url: &str,
        now: std::time::Instant,
    ) -> Result<(), LoadRefused> {
        // Real WKWebView delivers `didStartProvisionalNavigation:` before
        // `startURLSchemeTask:` (`r8diag1`: provisional_before_scheme=11,
        // scheme_before_provisional=0) and keeps `#fragment` in the task URL.
        let (main_frame, gate, ptr) = {
            let mut r = self.inner.lock().unwrap();
            let ptr = r.last_host_nav_ptr;
            if r.nav.approval_bound_to_host_nav
                && !r.nav.approval_provisional_confirmed
                && ptr != 0
                && r.nav.host_nav_ptr == ptr
            {
                let _ = r.nav.did_start_provisional(ptr);
            }
            let (_, main_frame) =
                policy::handle_scheme_task_approval(&mut r.nav, main_doc_url, url, now);
            (main_frame, r.gate.clone(), ptr)
        };
        if policy::open_preview_response(url, main_frame, None, &gate, &self.host.file_scope)
            .is_none()
        {
            let mut r = self.inner.lock().unwrap();
            r.nav.did_fail(0);
            r.provisional_url = None;
            return Err(LoadRefused::FileNotAllowed);
        }
        self.commit_for(ptr, url.to_string());
        Ok(())
    }

    /// Queues the answer the next `evaluate_script` gets.
    pub fn push_script_result(&self, result: Result<String, String>) {
        let mut r = self.inner.lock().unwrap();
        if r.script_results.len() >= MAX_SCRIPT_RESULTS {
            r.script_results.pop_front();
        }
        r.script_results.push_back(result);
    }

    fn commit(&self, url: String) {
        self.commit_for(0, url);
    }

    fn commit_for(&self, nav_ptr: usize, url: String) {
        let mut r = self.inner.lock().unwrap();
        // Never retain a spent `_hcap` capability token in history or
        // `committed_url` (B3).
        let stored = policy::strip_capability_param(&url);
        r.host_generation = r.host_generation.wrapping_add(1);
        r.gate.did_navigate(&stored, &self.host.file_scope);
        if nav_ptr != 0 {
            r.nav.did_commit_for(nav_ptr, stored.clone());
        } else {
            r.nav.did_commit(stored.clone());
        }
        r.provisional_url = None;
        r.push_history(stored);
        r.title.clear();
        r.loading = false;
        r.progress = 1.0;
        drop(r);
        (self.host.on_event)(&BrowserEvent::NavStateChanged);
    }

    /// Moves within history and re-commits that entry, as a back/forward load does.
    fn step(&self, delta: isize) {
        let mut r = self.inner.lock().unwrap();
        r.nav.clear_host_nav_state();
        r.last_host_nav_ptr = 0;
        r.provisional_url = None;
        let next = r.index as isize + delta;
        if next < 0 || next as usize >= r.history.len() {
            return;
        }
        r.index = next as usize;
        let url = r.history[r.index].clone();
        r.gate.did_navigate(&url, &self.host.file_scope);
        r.nav.did_commit(url);
        drop(r);
        (self.host.on_event)(&BrowserEvent::NavStateChanged);
    }

    /// The page reports a title or load progress (what KVO reports on macOS).
    pub fn simulate_progress(&self, title: &str, loading: bool, progress: f64) {
        let mut r = self.inner.lock().unwrap();
        r.title = title.to_string();
        r.loading = loading;
        r.progress = if progress.is_finite() {
            progress.clamp(0.0, 1.0)
        } else {
            0.0
        };
        drop(r);
        (self.host.on_event)(&BrowserEvent::NavStateChanged);
    }

    #[cfg(test)]
    fn simulate_web_content_terminated(&self) {
        let mut r = self.inner.lock().unwrap();
        r.host_generation = r.host_generation.wrapping_add(1);
        r.gate.clear_pin();
        r.nav.web_content_terminated();
        r.provisional_url = None;
        drop(r);
        (self.host.on_event)(&BrowserEvent::NavStateChanged);
    }

    /// The page navigates (link, form, script, frame). Returns the decision
    /// and applies it as the real backend would.
    pub fn simulate_page_navigation(
        &self,
        url: &str,
        main_frame: bool,
        download: bool,
    ) -> NavDecision {
        self.simulate_page_navigation_at(url, main_frame, download, std::time::Instant::now())
    }

    fn simulate_page_navigation_at(
        &self,
        url: &str,
        main_frame: bool,
        download: bool,
        now: std::time::Instant,
    ) -> NavDecision {
        let (gate, chain_tainted) = {
            let r = self.inner.lock().unwrap();
            let src = r.nav.committed_url.clone();
            (r.gate.clone(), r.nav.is_chain_tainted(&src, false))
        };
        let req = NavRequest {
            url,
            main_frame,
            from_host: false,
            download,
        };
        let decision = self.decide_nav(&req, &gate, chain_tainted);
        match &decision {
            NavDecision::Allow if main_frame => {
                let mut r = self.inner.lock().unwrap();
                let is_frag = policy::is_fragment_navigation(&r.nav.committed_url, url);
                // Real WKWebView silently cancels a conflicting page-initiated
                // `#fragment` navigation while a host load is in flight so it
                // does not drop the pending `loadRequest:` (`r8diag1` TRACE
                // lines 273-277).
                if !r
                    .nav
                    .decide_allow(url, Some(true), false, false, false, now)
                {
                    return decision;
                }
                if is_frag {
                    // Same-document `#fragment` navigation fires no
                    // `didCommitNavigation:` on WKWebView, so update history
                    // and `committed_url` without resetting any surviving
                    // pending approval from a slow host load (still stripping
                    // any `_hcap` capability token per B3).
                    let stored = policy::strip_capability_param(url);
                    r.push_history(stored.clone());
                    r.nav.committed_url = stored;
                    drop(r);
                    (self.host.on_event)(&BrowserEvent::NavStateChanged);
                    return decision;
                }
                drop(r);
                self.commit(url.to_string());
            }
            NavDecision::Allow => {}
            NavDecision::Block(reason) => {
                let is_redir = policy::handle_blocked_nav_action(
                    &mut self.inner.lock().unwrap().nav,
                    main_frame,
                    false,
                    reason,
                );
                let kind = policy::nav_block_kind(reason, main_frame, is_redir, chain_tainted);
                (self.host.on_event)(&BrowserEvent::NavigationBlocked {
                    url: gate.display_url(url),
                    reason: reason.clone(),
                    kind,
                })
            }
            NavDecision::Download => {
                let name = url.rsplit('/').next().unwrap_or("");
                self.simulate_download(name, "application/octet-stream");
            }
            NavDecision::LoadFile { path, suffix, .. } => {
                let _ = self.commit_file(path, suffix);
            }
        }
        decision
    }

    /// The page asks to open a window (`window.open`, `target=_blank`); always
    /// denied. Returns whether a window opened.
    pub fn simulate_popup(&self, url: &str) -> bool {
        let on_event = self.host.on_event.clone();
        let log = move |origin: &str| {
            on_event(&BrowserEvent::PopupDenied {
                origin: origin.to_string(),
            })
        };
        match policy::window_open_decision(url, Some(&log)) {
            policy::WindowOpenDecision::Deny => false,
        }
    }

    /// The user clicks a `<a target="_blank">`. Returns the URL handed to the OS browser.
    pub fn simulate_blank_link_click(
        &self,
        href: &str,
        is_trusted: bool,
        button: i64,
    ) -> Option<String> {
        let click = GuestClick {
            button: Some(button),
            is_trusted: Some(is_trusted),
            target: GuestTarget::Element {
                blank_anchor_href: Some(href),
            },
        };
        let target = policy::blank_link_external_target(&click)?;
        (self.host.open_external)(&target);
        (self.host.on_event)(&BrowserEvent::OpenedExternally {
            url: target.clone(),
        });
        Some(target)
    }

    pub fn simulate_permission(&self, permission: &str) -> bool {
        let r = self.inner.lock().unwrap();
        let portal = r.partition == crate::bridge::PORTAL_PARTITION;
        let ok = r.history.get(r.index).is_some_and(|u| {
            url::Url::parse(u).is_ok_and(|p| {
                p.scheme() == "http" && matches!(p.host_str(), Some("127.0.0.1" | "localhost"))
            })
        });
        let allowed = policy::is_permission_allowed_for_view(
            portal,
            r.init_options.is_inline_preview(),
            ok,
            permission,
        );
        drop(r);
        (self.host.on_event)(&BrowserEvent::Permission {
            permission: permission.into(),
            allowed,
        });
        allowed
    }

    /// A download starts; returns where it was saved, `None` when cancelled.
    pub fn simulate_download(&self, suggested: &str, mime: &str) -> Option<PathBuf> {
        (self.host.on_event)(&BrowserEvent::DownloadStarted {
            suggested: suggested.into(),
        });
        let plan = policy::download_plan(suggested, mime, &self.host.downloads_dir);
        let chosen = (self.host.choose_download_path)(&plan);
        match &chosen {
            Some(path) => {
                (self.host.on_event)(&BrowserEvent::DownloadFinished { path: path.clone() })
            }
            None => (self.host.on_event)(&BrowserEvent::DownloadFailed {
                reason: "cancelled".into(),
            }),
        }
        chosen
    }
}

impl WebViewBackend for RecordingWebView {
    fn edit_command(&mut self, command: crate::EditCommand) -> Result<(), String> {
        let mut r = self.inner.lock().unwrap();
        r.push_call(format!("edit_command {}", command.blink_name()));
        Ok(())
    }

    fn load_url(&mut self, url: &str) -> Result<(), LoadRefused> {
        self.inner
            .lock()
            .unwrap()
            .push_call(format!("load_url {url}"));
        let url = host_load_url(url)?;
        {
            let mut r = self.inner.lock().unwrap();
            if r.init_options.is_inline_preview() && !is_inline_preview_blank_url(&url) {
                return Err(LoadRefused::UnsupportedScheme);
            }
            r.nav.begin_non_local_load();
            r.provisional_url = None;
        }
        self.commit(url);
        Ok(())
    }
    fn load_file(&mut self, path_or_url: &str) -> Result<(), LoadRefused> {
        {
            let mut r = self.inner.lock().unwrap();
            r.push_call(format!("load_file {path_or_url}"));
            if !r.init_options.allow_local_file_scheme || r.init_options.ephemeral {
                return Err(LoadRefused::FileNotAllowed);
            }
        }
        let real = policy::real_local_path(path_or_url, &self.host.file_scope)
            .ok_or(LoadRefused::FileNotAllowed)?;
        self.commit_file(&real, "")
    }
    fn load_html(&mut self, html: &str) {
        {
            let mut r = self.inner.lock().unwrap();
            r.push_call(format!("load_html {} bytes", html.len()));
            r.last_html = Some(html.to_owned());
            r.nav.begin_non_local_load();
            r.provisional_url = None;
        }
        self.commit("about:blank".to_string());
    }
    fn set_inspectable(&mut self, on: bool) {
        let mut r = self.inner.lock().unwrap();
        r.push_call(format!("set_inspectable {on}"));
        r.inspectable = on;
    }
    fn go_back(&mut self) {
        self.inner.lock().unwrap().push_call("go_back".into());
        self.step(-1);
    }
    fn go_forward(&mut self) {
        self.inner.lock().unwrap().push_call("go_forward".into());
        self.step(1);
    }
    fn reload(&mut self) {
        let mut r = self.inner.lock().unwrap();
        r.push_call("reload".into());
        r.nav.clear_host_nav_state();
        r.last_host_nav_ptr = 0;
        r.provisional_url = None;
    }
    fn stop(&mut self) {
        let mut r = self.inner.lock().unwrap();
        r.push_call("stop".into());
        r.nav.clear_host_nav_state();
        r.last_host_nav_ptr = 0;
        r.provisional_url = None;
    }
    fn nav_state(&self) -> NavState {
        let r = self.inner.lock().unwrap();
        NavState {
            url: r
                .gate
                .display_url(&r.history.get(r.index).cloned().unwrap_or_default()),
            title: r.title.clone(),
            can_go_back: r.index > 0,
            can_go_forward: r.index + 1 < r.history.len(),
            loading: r.loading,
            progress: r.progress,
        }
    }
    fn file_pin(&self) -> Option<FilePin> {
        self.inner.lock().unwrap().gate.pin().cloned()
    }
    fn partition(&self) -> String {
        self.inner.lock().unwrap().partition.clone()
    }
    fn evaluate_script(&mut self, script: &str, done: Box<dyn FnOnce(Result<String, String>)>) {
        let mut r = self.inner.lock().unwrap();
        r.push_call(format!("evaluate_script {script}"));
        let result = r
            .script_results
            .pop_front()
            .unwrap_or_else(|| Ok(String::new()));
        drop(r);
        done(result);
    }
}

#[path = "inline_preview.rs"]
mod inline_preview;

#[cfg(test)]
mod fuzz_tests;
#[cfg(test)]
mod nav_tests;
#[cfg(test)]
mod tests;
