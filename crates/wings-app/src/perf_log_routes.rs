//! Secondary-surface route-timing and hide/evict lifecycle helpers split out of `secondary.rs`.
use super::{SecondarySurfaceHost, perf_log};
use crate::globals::{
    SecondaryHostMeta, WebViewHostGlobal, clear_secondary_host_meta_for, secondary_host_meta_for,
};
use gpui::{App, BorrowAppContext};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use wings_webview::{PortalBridgeToWeb, WebViewHost};

pub(super) fn settle_open_route(host_id: u64, ok: bool, await_guest: bool, route: &str) {
    if ok {
        if !await_guest {
            perf_log::finish_route_for(host_id, route);
        }
    } else {
        perf_log::cancel_route_for(host_id);
    }
}

impl SecondarySurfaceHost {
    /// Returns the monotonic hide/show generation counter for idle eviction.
    pub const fn idle_generation(&self) -> u64 {
        self.idle_generation
    }

    pub(crate) fn host_meta(&self, cx: &App) -> SecondaryHostMeta {
        secondary_host_meta_for(self.window_id, cx)
    }

    pub(crate) fn with_host<R>(&self, cx: &App, f: impl FnOnce(&WebViewHost) -> R) -> Option<R> {
        cx.try_global::<WebViewHostGlobal>()?
            .host(self.window_id)
            .map(f)
    }

    pub(crate) fn with_host_mut<R>(
        &self,
        cx: &mut App,
        f: impl FnOnce(&mut WebViewHost) -> R,
    ) -> Option<R> {
        if !cx.has_global::<WebViewHostGlobal>() {
            return None;
        }
        let window_id = self.window_id;
        cx.update_global::<WebViewHostGlobal, _>(|global, _| global.host_mut(window_id).map(f))
    }

    pub(crate) fn embed_origin(&self, cx: &App) -> Option<String> {
        self.with_host(cx, |host| host.embed_server().and_then(|s| s.origin()))
            .flatten()
    }

    pub(crate) fn post_if_mounted(
        &self,
        cx: &mut App,
        build: impl FnOnce() -> PortalBridgeToWeb,
    ) -> bool {
        self.owns_slot(cx)
            && self
                .with_host_mut(cx, |h| {
                    let m = h.is_mounted();
                    if m {
                        h.post_bridge_message(build());
                    }
                    m
                })
                .unwrap_or(false)
    }

    /// Returns the current number of mounted webviews for this window (`0` or `1`).
    pub fn active_count(&self, cx: &App) -> usize {
        self.with_host(cx, WebViewHost::view_count).unwrap_or(0)
    }

    /// Whether this window has a page, shown or not.
    pub(crate) fn has_page(&self, cx: &App) -> bool {
        self.owns_slot(cx) && self.active_count(cx) > 0
    }

    /// Whether this window shows its mounted page.
    pub(crate) fn is_shown(&self, cx: &App) -> bool {
        self.owns_slot(cx)
            && self
                .with_host(cx, |host| host.is_mounted() && !host.is_hidden())
                .unwrap_or(false)
    }

    /// Hides the page this window shows and returns the new idle generation. `None` when none was
    /// shown: a page that is already closed keeps the time it has been closed for.
    pub fn hide_for_chats(&mut self, now: Instant, cx: &mut App) -> Option<u64> {
        perf_log::cancel_route_for(self.host_id);
        self.active_destination = None;
        if !self.is_shown(cx) {
            return None;
        }
        self.idle_generation = self.idle_generation.wrapping_add(1);
        let _ = self.with_host_mut(cx, |host| host.set_active_at(false, now));
        Some(self.idle_generation)
    }

    /// Evicts a hidden secondary surface once `ttl` has elapsed.
    pub fn evict_if_idle(&mut self, now: Instant, ttl: Duration, cx: &mut App) -> bool {
        self.evict_with(cx, |host| host.evict_idle(now, ttl))
    }

    /// Evicts this window's surface now.
    pub(crate) fn evict(&mut self, cx: &mut App) -> bool {
        self.evict_with(cx, WebViewHost::force_evict)
    }

    fn evict_with(&mut self, cx: &mut App, evict: impl FnOnce(&mut WebViewHost) -> bool) -> bool {
        if !self.owns_slot(cx) {
            return false;
        }
        let evicted = self.with_host_mut(cx, evict).unwrap_or(false);
        if evicted {
            self.upstream.set_window_scope(None);
            perf_log::cancel_route_for(self.host_id);
            clear_secondary_host_meta_for(self.window_id, cx);
            (self.loopback_url, self.active_route, self.last_note) = (None, None, None);
            (self.slot_handle, self.force_reload, self.runtime_missing) = (None, false, false);
            self.async_init_error = Rc::new(RefCell::new(None));
            self.guest_route.replace(None);
            self.last_synced_theme.set(None);
            self.last_bounds.set(None);
            self.ahead.ready = false;
            self.reveal.reset();
        }
        evicted
    }
}
