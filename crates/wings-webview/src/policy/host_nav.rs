use super::approval::{DocumentApproval, HOST_NAV_TIMEOUT, is_valid_local_source_url};
use super::navigation::{
    HostLoads, extract_capability_param, is_non_local_scheme, mint_capability_token,
    with_capability_param,
};
use super::redact::{
    fragment_conflicts_with_host_load, is_fragment_navigation, records_document_approval,
    same_url_without_fragment,
};

/// Upper bound on concurrently tracked redirected `WKNavigation*` pointers so
/// silently dropped terminal callbacks cannot grow tracking state or retained
/// WebKit navigation objects without bound. Overflow latches
/// `terminated_locked = true` so the view fails closed until a verified host
/// load commits.
const MAX_TRACKED_REDIRECT_NAVS: usize = 256;

/// Navigation state shared between the macOS `WKWebView` delegates and
/// [`crate::RecordingWebView`] so every reset, supersession, timeout,
/// `WKNavigation*` identity binding, and approval rule executes identically on
/// Linux and macOS.
///
/// Desktop's pin moves only on a cross-document commit
/// (Hermes Desktop (`preview-file-scope.ts:121-139`)); the in-flight guard and
/// `HOST_NAV_TIMEOUT` are WebKit-specific guards against silent drops
/// (`r8diag1` TRACE lines 273-277) and never add UI.
#[derive(Clone, Debug, Default)]
pub struct HostNavTracker {
    pub host_loads: HostLoads,
    pub approval: DocumentApproval,
    pub committed_url: String,
    /// True while a host-initiated `loadRequest:` is waiting for its
    /// provisional start; cancels conflicting page `#fragment` navigations so
    /// WKWebView does not drop the pending load. Cleared by `reset()`, terminal
    /// callbacks, or `HOST_NAV_TIMEOUT` expiry (without clearing `host_loads`
    /// or `approval`).
    pub host_nav_in_flight: bool,
    /// `WKNavigation*` returned by `loadRequest:` (0 when idle or unknown).
    pub host_nav_ptr: usize,
    /// Start time of the pre-callback silent-drop timer. Cleared on `reset()`,
    /// expiry, or once WebKit calls `didStartProvisionalNavigation:` with the
    /// matching `host_nav_ptr`.
    pub host_nav_started_at: Option<std::time::Instant>,
    /// True once WebKit has delivered `didStartProvisionalNavigation:` matching
    /// `host_nav_ptr`. After provisional start, no timer applies: the load
    /// stays in flight until a terminal callback, reset, or superseding load
    /// (matching Hermes Desktop's `loadURL`).
    pub host_nav_provisional_started: bool,
    /// True when the pending `approval` relied on matching `host_loads` for a
    /// non-committed origin, so `didStartProvisionalNavigation:` must confirm
    /// `nav_ptr == approval_nav_ptr` before `take_approved_document` grants
    /// `main_frame = true`. Closes the "active host record" caveat for
    /// previously-visited pins whose token+secret a page could have cached.
    pub approval_bound_to_host_nav: bool,
    /// `WKNavigation*` that the pending host-bound approval requires.
    pub approval_nav_ptr: usize,
    /// True only after `didStartProvisionalNavigation:` matches a non-zero
    /// `approval_nav_ptr`. Host-bound approvals fail closed in
    /// `take_approved_document` / `take_approved_document_for` until this is `true`.
    pub approval_provisional_confirmed: bool,
    /// True when the active main-frame navigation chain has touched any
    /// non-local scheme (`http:`, `https:`, `about:`, `data:`, `blob:`,
    /// `javascript:`, or any other non-local scheme) and has not yet
    /// terminated or committed a fresh local preview (W1).
    pub active_chain_non_local: bool,
    /// `WKNavigation*` pointers that have received a server redirect
    /// (`didReceiveServerRedirectForProvisionalNavigation:`) and must never
    /// end in a `file:` or `hermes-preview:` load (W1). Backed by retained
    /// `WKNavigation` objects in `macos::Shared`.
    pub tainted_nav_ptrs: Vec<usize>,
    /// True after `webViewWebContentProcessDidTerminate:` until a new verified
    /// host load commits with no tainted redirects in flight. Fails CLOSED:
    /// every local `file:` / `hermes-preview:` action is denied (B1 / A14).
    pub terminated_locked: bool,
    /// True while at least one redirecting navigation has not ended or been
    /// consumed by a blocked main-frame action (`NavBlockKind::UnsafeRedirect`,
    /// `-311`, B7). Kept in sync with `pending_server_redirect_navs` (W5).
    pub pending_server_redirect: bool,
    /// Per-navigation `WKNavigation*` values (0 when WebKit passed null) that
    /// received a server redirect and have not yet ended or been consumed (W5).
    pending_server_redirect_navs: Vec<usize>,
}

impl HostNavTracker {
    /// Clears only in-flight host-navigation state, `host_loads`, and pending
    /// document approvals while preserving `committed_url`,
    /// `active_chain_non_local`, `tainted_nav_ptrs`, `terminated_locked`, and
    /// `pending_server_redirect` (taint is monotonic for the life of a chain, B1).
    pub fn clear_host_nav_state(&mut self) {
        self.host_nav_in_flight = false;
        self.host_nav_ptr = 0;
        self.host_nav_started_at = None;
        self.host_nav_provisional_started = false;
        self.host_loads.clear();
        self.approval.clear();
        self.approval_bound_to_host_nav = false;
        self.approval_nav_ptr = 0;
        self.approval_provisional_confirmed = false;
    }

    /// Full teardown reset: clears all in-flight host-navigation state,
    /// `host_loads`, pending document approvals, redirect taint, and
    /// termination lock while preserving `committed_url`. Use only for view
    /// teardown (`Drop`) or explicit test resets; runtime transitions must use
    /// [`Self::clear_host_nav_state`] so taint remains monotonic (B1).
    pub fn reset(&mut self) {
        self.clear_host_nav_state();
        self.active_chain_non_local = false;
        self.tainted_nav_ptrs.clear();
        self.terminated_locked = false;
        self.pending_server_redirect = false;
        self.pending_server_redirect_navs.clear();
    }

    /// Starts a host-initiated preview document load (`loadRequest:`),
    /// clearing any prior pending host load and approval while preserving
    /// any existing chain taint (`active_chain_non_local`, `tainted_nav_ptrs`,
    /// `terminated_locked`) so an older tainted redirect can never escape (B1 / A13).
    pub fn begin_host_load(&mut self, url: String, now: std::time::Instant) {
        self.clear_host_nav_state();
        self.host_loads.push(url);
        self.host_nav_in_flight = true;
        self.host_nav_started_at = Some(now);
    }

    /// Starts a host-initiated preview document load bearing a fresh 256-bit
    /// OS-CSPRNG capability token (`_hcap=<hex>`), returning the URL to pass to
    /// `loadRequest:`. Preserves any existing chain taint (B1 / B3).
    pub fn begin_host_load_with_cap(&mut self, base_url: &str, now: std::time::Instant) -> String {
        let cap = mint_capability_token();
        let url = with_capability_param(base_url, &cap);
        self.begin_host_load(url.clone(), now);
        url
    }

    /// Starts a host-initiated non-local main-frame load (`load_url`,
    /// `load_html`), clearing any prior host load and marking the active chain
    /// non-local so any redirect to `file:` or `hermes-preview:` is blocked.
    /// Preserves any existing `tainted_nav_ptrs` and `terminated_locked` (B1).
    pub fn begin_non_local_load(&mut self) {
        self.clear_host_nav_state();
        self.active_chain_non_local = true;
    }

    /// `didReceiveServerRedirectForProvisionalNavigation:`: a server redirect
    /// may never land on a `file:` or `hermes-preview:` document. Records
    /// `nav_ptr` as tainted, marks the active chain non-local, and revokes any
    /// pending host-load record or document approval.
    pub fn did_server_redirect(&mut self, nav_ptr: usize, _url: &str) {
        self.active_chain_non_local = true;
        if !self.pending_server_redirect_navs.contains(&nav_ptr) {
            if self.pending_server_redirect_navs.len() >= MAX_TRACKED_REDIRECT_NAVS {
                self.pending_server_redirect_navs.remove(0);
            }
            self.pending_server_redirect_navs.push(nav_ptr);
        }
        self.pending_server_redirect = true;
        if nav_ptr != 0 && !self.tainted_nav_ptrs.contains(&nav_ptr) {
            if self.tainted_nav_ptrs.len() >= MAX_TRACKED_REDIRECT_NAVS {
                self.terminated_locked = true;
                self.tainted_nav_ptrs.remove(0);
            }
            self.tainted_nav_ptrs.push(nav_ptr);
        }
        self.host_loads.clear();
        self.approval.clear();
        self.approval_bound_to_host_nav = false;
        self.approval_nav_ptr = 0;
        self.approval_provisional_confirmed = false;
    }

    /// Consumes the `pending_server_redirect` state for `NavBlockKind`
    /// classification of a blocked main-frame local navigation (B7).
    pub fn take_pending_server_redirect(&mut self) -> bool {
        let had = !self.pending_server_redirect_navs.is_empty();
        self.pending_server_redirect_navs.clear();
        self.pending_server_redirect = false;
        had
    }

    /// Whether any unended server redirect is currently pending (W5 / B4).
    pub fn has_pending_server_redirect(&self) -> bool {
        !self.pending_server_redirect_navs.is_empty()
    }

    /// Whether a specific `WKNavigation*` (or `0` for null) currently has an
    /// unended, unconsumed server redirect (W5).
    pub fn has_pending_server_redirect_for(&self, nav_ptr: usize) -> bool {
        self.pending_server_redirect_navs.contains(&nav_ptr)
    }

    /// Whether a specific `WKNavigation*` has been tainted by a server redirect.
    pub fn is_nav_tainted(&self, nav_ptr: usize) -> bool {
        nav_ptr != 0 && self.tainted_nav_ptrs.contains(&nav_ptr)
    }

    /// Whether the current navigation chain has touched any non-local origin,
    /// is locked after WebContent termination, or has a missing, whitespace-only,
    /// unparsable, or non-local `source_url` on a non-host navigation
    /// (B1 / B2 / A6 / M3).
    pub fn is_chain_tainted(&self, source_url: &str, from_host: bool) -> bool {
        if self.active_chain_non_local
            || !self.tainted_nav_ptrs.is_empty()
            || self.terminated_locked
        {
            return true;
        }
        !from_host
            && (!is_valid_local_source_url(source_url)
                || (!self.committed_url.is_empty()
                    && !is_valid_local_source_url(&self.committed_url)))
    }

    /// Records the `WKNavigation*` pointer returned by `loadRequest:`. A null
    /// pointer (0) means WebKit started no navigation, so clear host-load state
    /// without clearing any existing taint (B1).
    /// Records `nav_ptr` whenever a host load is in flight OR still queued in
    /// `host_loads` (so a pre-return `expire_if_stale` never makes the host's
    /// own load fail closed — W2).
    pub fn finish_load_request(&mut self, nav_ptr: usize) {
        if nav_ptr == 0 {
            self.clear_host_nav_state();
        } else {
            if self.host_nav_in_flight || !self.host_loads.is_empty() {
                self.host_nav_ptr = nav_ptr;
            }
            if self.approval_bound_to_host_nav && self.approval_nav_ptr == 0 {
                self.approval_nav_ptr = nav_ptr;
                self.approval.bind_nav_ptr(nav_ptr);
            }
        }
    }

    /// Internal WebKit-specific silent-drop guard: once `HOST_NAV_TIMEOUT`
    /// elapses with no `didStartProvisionalNavigation:`, release only the
    /// fragment-suppression state (`host_nav_in_flight` and
    /// `host_nav_started_at`). Never clears `host_loads`, `approval`, or
    /// `host_nav_ptr`, so a legitimate slow host load still succeeds once
    /// WebKit calls back.
    pub fn expire_if_stale(&mut self, now: std::time::Instant) -> bool {
        if let Some(started) = self.host_nav_started_at
            && now.saturating_duration_since(started) >= HOST_NAV_TIMEOUT
        {
            self.host_nav_in_flight = false;
            self.host_nav_started_at = None;
            return true;
        }
        false
    }

    /// Whether a host load is currently suppressing conflicting page
    /// `#fragment` navigations (after checking silent-drop expiry).
    pub fn is_host_load_in_flight(&mut self, now: std::time::Instant) -> bool {
        self.expire_if_stale(now);
        self.host_nav_in_flight
    }

    /// Non-consuming check whether `url` matches the pending host load
    /// (ignoring only `#fragment`). The record stays eligible for the host's
    /// own navigation until a matching `did_start_provisional` confirms
    /// `host_nav_ptr`, a terminal/reset callback clears it, or a superseding
    /// `begin_host_load` replaces it — so a racing page cannot steal and
    /// destroy the host's slot before WebKit delivers the host's own
    /// `decidePolicyForNavigationAction`.
    pub fn matches_host_load(&mut self, url: &str, now: std::time::Instant) -> bool {
        let _ = self.expire_if_stale(now);
        self.host_loads.matches(url)
    }

    /// Strict host-load match requiring a host-minted capability token in
    /// `host_loads` and a constant-time match in `url` (B3).
    pub fn matches_host_load_cap(&mut self, url: &str, now: std::time::Instant) -> bool {
        let _ = self.expire_if_stale(now);
        self.host_loads.matches_cap(url)
    }

    /// Backwards-compatible alias for [`Self::matches_host_load`]. Expiry
    /// never drops the latest host record, and a racing page navigation never
    /// destroys the host's slot; `host_loads` is cleared only on matching
    /// `did_start_provisional`, terminal/reset callbacks, or superseding loads.
    pub fn take_host_load(&mut self, url: &str, now: std::time::Instant) -> bool {
        self.matches_host_load(url, now)
    }

    /// Consumes a matching approved document once, checking both the retained
    /// `WKNavigation` identity and the URL (ignoring `#fragment`).
    /// Host-bound approvals fail closed until `did_start_provisional` confirms
    /// a non-zero `approval_nav_ptr`, and any task presenting a different or
    /// null `nav_ptr` is refused without destroying the host's confirmed
    /// approval (W4).
    pub fn take_approved_document_for(
        &mut self,
        nav_ptr: usize,
        url: &str,
        now: std::time::Instant,
    ) -> bool {
        let _ = self.expire_if_stale(now);
        if self.approval_bound_to_host_nav {
            if !self.approval_provisional_confirmed
                || nav_ptr == 0
                || self.approval_nav_ptr == 0
                || nav_ptr != self.approval_nav_ptr
            {
                return false;
            }
        } else if self.approval.pending_nav_ptr() != 0 && nav_ptr != self.approval.pending_nav_ptr()
        {
            return false;
        }
        let ok = self.approval.take_for(nav_ptr, url);
        if ok {
            self.approval_bound_to_host_nav = false;
            self.approval_nav_ptr = 0;
            self.approval_provisional_confirmed = false;
        }
        ok
    }

    /// Strict macOS `WKURLSchemeTask` entry point: requires a host-minted,
    /// single-use 256-bit capability token in `url` (constant-time compare),
    /// provisional confirmation of the matching non-zero `WKNavigation*`, and
    /// an exact URL match (ignoring `#fragment`). Any approval without a
    /// capability token is rejected (`WKURLSchemeTask` has no `WKNavigation*`,
    /// B3 / A11c).
    pub fn take_approved_document_cap(&mut self, url: &str, now: std::time::Instant) -> bool {
        let _ = self.expire_if_stale(now);
        if !self.approval_bound_to_host_nav
            || !self.approval_provisional_confirmed
            || self.approval_nav_ptr == 0
            || !self.approval.has_capability()
        {
            return false;
        }
        let nav_ptr = self.approval_nav_ptr;
        self.take_approved_document_for(nav_ptr, url, now)
    }

    /// Consumes a matching approved document once when the caller has no
    /// separate `WKNavigation*` handle (macOS `WKURLSchemeTask` uses
    /// [`Self::take_approved_document_cap`] so unkeyed approvals can never be
    /// consumed; callers with a navigation pointer use
    /// [`Self::take_approved_document_for`]).
    /// Expiry never drops an approved document; only terminal callbacks, stop,
    /// superseding loads, `WKNavigation*` mismatch in `did_start_provisional`,
    /// or `reset()` do. Host-bound approvals fail closed until
    /// `did_start_provisional` confirms a non-zero `approval_nav_ptr`.
    pub fn take_approved_document(&mut self, url: &str, now: std::time::Instant) -> bool {
        let nav_ptr = if self.approval_bound_to_host_nav {
            if !self.approval_provisional_confirmed {
                return false;
            }
            self.approval_nav_ptr
        } else {
            self.approval.pending_nav_ptr()
        };
        self.take_approved_document_for(nav_ptr, url, now)
    }

    /// `didStartProvisionalNavigation:`:
    /// - If `nav_ptr` was tainted by a server redirect, revoke any pending
    ///   host-load/approval and fail closed.
    /// - If a pending approval is bound to the host's `WKNavigation*` (a
    ///   non-committed origin that matched `host_loads`) and either `nav_ptr`
    ///   is nil (0), `approval_nav_ptr` is still 0 (`loadRequest:` has not
    ///   returned yet), or `nav_ptr != approval_nav_ptr`, revoke that approval
    ///   immediately and fail closed so `startURLSchemeTask` rejects the
    ///   navigation.
    /// - If `nav_ptr` and `host_nav_ptr` are both non-zero and match, disarm
    ///   the pre-start silent-drop timer (`host_nav_started_at = None`), mark
    ///   `host_nav_provisional_started = true`, clear `host_loads` (consumed
    ///   by the confirmed host navigation), and confirm any matching
    ///   host-bound approval.
    ///
    /// Returns `true` when `nav_ptr` matched the active non-zero host `WKNavigation*`.
    pub fn did_start_provisional(&mut self, nav_ptr: usize) -> bool {
        if self.is_nav_tainted(nav_ptr) {
            self.approval.clear();
            self.approval_bound_to_host_nav = false;
            self.approval_nav_ptr = 0;
            self.approval_provisional_confirmed = false;
            self.host_loads.clear();
            return false;
        }
        if self.approval_bound_to_host_nav
            && (nav_ptr == 0 || self.approval_nav_ptr == 0 || nav_ptr != self.approval_nav_ptr)
        {
            self.approval.clear();
            self.approval_bound_to_host_nav = false;
            self.approval_nav_ptr = 0;
            self.approval_provisional_confirmed = false;
            return false;
        }
        if nav_ptr != 0 && self.host_nav_ptr != 0 && nav_ptr == self.host_nav_ptr {
            self.host_nav_started_at = None;
            self.host_nav_provisional_started = true;
            self.host_loads.clear();
            if self.approval_bound_to_host_nav
                && self.approval_nav_ptr != 0
                && nav_ptr == self.approval_nav_ptr
            {
                self.approval_provisional_confirmed = true;
                self.approval.bind_nav_ptr(nav_ptr);
            }
            return true;
        }
        false
    }

    /// Processes an allowed navigation action. Returns `false` when a
    /// conflicting page-initiated `#fragment` navigation must be silently
    /// cancelled (`NAV_CANCEL`) so WKWebView does not drop the in-flight
    /// host load (`r8diag1` TRACE lines 273-277).
    pub fn decide_allow(
        &mut self,
        url: &str,
        target_is_main: Option<bool>,
        from_host: bool,
        consumed_host_load: bool,
        is_reload: bool,
        now: std::time::Instant,
    ) -> bool {
        let host_load_in_flight = self.is_host_load_in_flight(now);
        let committed = self.committed_url.clone();
        if fragment_conflicts_with_host_load(
            &committed,
            url,
            target_is_main,
            from_host,
            host_load_in_flight,
        ) {
            return false;
        }
        let reload_mismatch =
            is_reload && (committed.is_empty() || !same_url_without_fragment(&committed, url));
        if target_is_main == Some(true)
            && !consumed_host_load
            && (reload_mismatch || (!is_reload && !is_fragment_navigation(&committed, url)))
        {
            // Any superseding non-fragment main-frame navigation that did not
            // consume the pending host load (http/https/about/data/blob/
            // hermes-preview, JS history.back/forward, or a mismatched reload)
            // ends any prior provisional host load, host_loads, and approval
            // without clearing existing chain taint (B1).
            self.clear_host_nav_state();
        }
        if target_is_main == Some(true) && is_non_local_scheme(url) {
            // Any non-local hop taints the active main-frame chain until it
            // commits a local document (B1 / W1), so a subsequent redirect to
            // file: or hermes-preview: is refused even before did_commit fires.
            self.active_chain_non_local = true;
        }
        if consumed_host_load && !self.host_nav_provisional_started {
            // Re-arm fragment suppression until didStartProvisionalNavigation
            // or a terminal callback (if provisional start never arrives,
            // expiry releases only host_nav_in_flight, keeping approval).
            // Once provisional start has fired, no timer applies.
            self.host_nav_in_flight = true;
            self.host_nav_started_at = Some(now);
        }
        let can_approve_host_cap = consumed_host_load
            && self.host_loads.has_capability()
            && self.tainted_nav_ptrs.is_empty();
        // A `_hcap` URL is strictly host-minted: a non-host navigation bearing
        // `_hcap` must never record an unkeyed approval (B3).
        let unkeyed_cap_attempt = !consumed_host_load && extract_capability_param(url).is_some();
        if !unkeyed_cap_attempt
            && ((!self.active_chain_non_local
                && self.tainted_nav_ptrs.is_empty()
                && !self.terminated_locked)
                || can_approve_host_cap)
            && records_document_approval(url, target_is_main)
        {
            let wrote = if is_reload {
                !committed.is_empty() && same_url_without_fragment(&committed, url)
            } else {
                !is_fragment_navigation(&committed, url)
            };
            if wrote {
                // Bind EVERY host load (including same-origin A -> A2 and
                // reloads) to `host_nav_ptr` — never leave a `nav_ptr = 0`
                // wildcard (B3).
                self.approval_bound_to_host_nav = consumed_host_load;
                self.approval_nav_ptr = if self.approval_bound_to_host_nav {
                    self.host_nav_ptr
                } else {
                    0
                };
                self.approval_provisional_confirmed = false;
                let cap = if consumed_host_load {
                    extract_capability_param(url).map(str::to_string)
                } else {
                    None
                };
                self.approval.approve_for_against_with_cap(
                    self.approval_nav_ptr,
                    url,
                    &committed,
                    is_reload,
                    cap,
                );
            }
        }
        true
    }

    /// Clears host-load state when a host-initiated navigation action is
    /// blocked or diverted to a download, preserving redirect/chain taint
    /// and termination lock so taint stays monotonic (B1 / A8).
    pub fn decide_non_allow(&mut self, from_host: bool) {
        if from_host {
            self.clear_host_nav_state();
        }
    }

    /// `didCommitNavigation:` for a specific `WKNavigation*`: clears host-load
    /// state, drops only matching `nav_ptr` from `tainted_nav_ptrs`, and clears
    /// `active_chain_non_local` / `terminated_locked` only on a clean local
    /// commit with no remaining tainted redirects (and, after termination, only
    /// for a verified host load).
    pub fn did_commit_for(&mut self, nav_ptr: usize, url: String) {
        let verified_host = nav_ptr != 0
            && nav_ptr == self.host_nav_ptr
            && self.host_nav_provisional_started
            && !self.is_nav_tainted(nav_ptr);
        let nav_was_tainted = self.is_nav_tainted(nav_ptr);
        self.committed_url = url;
        self.clear_host_nav_state();
        if nav_ptr != 0 {
            self.tainted_nav_ptrs.retain(|&p| p != nav_ptr);
            self.clear_pending_redirect_if_ended(nav_ptr);
        }
        if !is_valid_local_source_url(&self.committed_url) || nav_was_tainted {
            self.active_chain_non_local = true;
        } else if self.tainted_nav_ptrs.is_empty() && (!self.terminated_locked || verified_host) {
            self.active_chain_non_local = false;
            self.terminated_locked = false;
            self.pending_server_redirect = false;
            self.pending_server_redirect_navs.clear();
        }
    }

    /// `didCommitNavigation:` without a navigation pointer: clears host-load
    /// state while preserving any in-flight `tainted_nav_ptrs` and
    /// `terminated_locked` (B1). Empty or non-local URLs fail closed (M3).
    pub fn did_commit(&mut self, url: String) {
        self.committed_url = url;
        self.clear_host_nav_state();
        if !is_valid_local_source_url(&self.committed_url) {
            self.active_chain_non_local = true;
        } else if self.tainted_nav_ptrs.is_empty() && !self.terminated_locked {
            self.active_chain_non_local = false;
            self.pending_server_redirect = false;
            self.pending_server_redirect_navs.clear();
        }
    }

    /// Clears only `nav_ptr`'s entry from `pending_server_redirect_navs` (W5),
    /// keeping any other overlapping redirecting navigation pending. Never
    /// clears `active_chain_non_local` or `terminated_locked`.
    fn clear_pending_redirect_if_ended(&mut self, nav_ptr: usize) {
        self.pending_server_redirect_navs.retain(|&p| p != nav_ptr);
        self.pending_server_redirect = !self.pending_server_redirect_navs.is_empty();
    }

    /// `didFailProvisionalNavigation:` / `didFailNavigation:`: preserves
    /// `active_chain_non_local` and `terminated_locked`, drops only a matching
    /// non-zero `nav_ptr` from `tainted_nav_ptrs`, clears stale
    /// `pending_server_redirect` (M3), and clears host-load state only when
    /// `nav_ptr` is null, idle, or matches `host_nav_ptr` (B1 / A15).
    pub fn did_fail(&mut self, nav_ptr: usize) {
        let active = self.host_nav_ptr;
        if nav_ptr == 0 {
            self.clear_host_nav_state();
        } else if active == 0 || nav_ptr == active {
            self.clear_host_nav_state();
            self.tainted_nav_ptrs.retain(|&p| p != nav_ptr);
        } else {
            self.tainted_nav_ptrs.retain(|&p| p != nav_ptr);
        }
        self.clear_pending_redirect_if_ended(nav_ptr);
    }

    /// `didFinishNavigation:`: clears host-load state when `nav_ptr` matches
    /// the active load (or is null/unknown); otherwise drops only `nav_ptr`
    /// from `tainted_nav_ptrs`. Clears stale `pending_server_redirect` (M3)
    /// and never clears `active_chain_non_local` or `terminated_locked` (B1).
    pub fn did_finish(&mut self, nav_ptr: usize, now: std::time::Instant) {
        let _ = self.expire_if_stale(now);
        let active = self.host_nav_ptr;
        if nav_ptr == 0 || active == 0 || nav_ptr == active {
            self.clear_host_nav_state();
            if nav_ptr != 0 {
                self.tainted_nav_ptrs.retain(|&p| p != nav_ptr);
            }
        } else {
            self.tainted_nav_ptrs.retain(|&p| p != nav_ptr);
        }
        self.clear_pending_redirect_if_ended(nav_ptr);
    }

    /// `webViewWebContentProcessDidTerminate:`: clears in-flight host-load
    /// state while preserving any existing taint and latching
    /// `terminated_locked = true` so every local `file:` / preview load fails
    /// closed until a new verified host load commits (B1 / A14).
    /// Desktop discards active guest activity leases on `render-process-gone`
    /// (Hermes Desktop (`preview-guest-throttle.ts:195`)).
    pub fn web_content_terminated(&mut self) {
        self.clear_host_nav_state();
        self.terminated_locked = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_local_commits_never_clear_taint_or_termination_lock() {
        let now = std::time::Instant::now();
        let valid = "hermes-preview://tok/sec/index.html";
        for bad in [
            "file://",
            "file:///",
            "file://evil.example/a",
            "file://user:pass@localhost/a",
            "file:///tmp/a\r\nb",
            " file:///tmp/a",
            "hermes-preview://",
            "hermes-preview:///a",
            "hermes-preview://tok:80/sec/a",
            "hermes-preview://user:pass@tok/sec/a",
            "hermes-preview://tok\\sec/a",
        ] {
            let mut hn = HostNavTracker {
                active_chain_non_local: true,
                ..Default::default()
            };
            hn.did_commit(bad.to_string());
            assert!(hn.active_chain_non_local, "did_commit({bad:?})");
            assert!(hn.is_chain_tainted(valid, false), "tainted({bad:?})");

            let mut locked = HostNavTracker::default();
            locked.web_content_terminated();
            let _ = locked.begin_host_load_with_cap(valid, now);
            locked.finish_load_request(0x100);
            assert!(locked.did_start_provisional(0x100));
            locked.did_commit_for(0x100, bad.to_string());
            assert!(locked.terminated_locked, "did_commit_for({bad:?})");
            assert!(locked.active_chain_non_local, "did_commit_for({bad:?})");
        }

        let direct = HostNavTracker {
            committed_url: "file://evil.example/a".to_string(),
            ..Default::default()
        };
        assert!(direct.is_chain_tainted(valid, false));
    }

    #[test]
    fn did_server_redirect_bounds_tracked_navs_and_latches_lock_on_overflow() {
        let mut hn = HostNavTracker::default();
        for p in 1..=(MAX_TRACKED_REDIRECT_NAVS + 20) {
            hn.did_server_redirect(p, "https://evil.example/r");
        }
        assert_eq!(hn.tainted_nav_ptrs.len(), MAX_TRACKED_REDIRECT_NAVS);
        assert_eq!(
            hn.pending_server_redirect_navs.len(),
            MAX_TRACKED_REDIRECT_NAVS
        );
        assert!(hn.pending_server_redirect);
        assert!(hn.active_chain_non_local);
        assert!(hn.terminated_locked);
        assert!(hn.is_nav_tainted(MAX_TRACKED_REDIRECT_NAVS + 20));
    }
}
