//! Connects [`GatewayPortalUpstream`]'s in-memory settings cache to GPUI:
//! advances the visit counter on settings opens, attaches one bounded
//! background-refresh event pump per `App`, seeds unscoped `model.options`
//! snapshots from the native model picker when they share the active gateway
//! account and agent, and kicks off route-scoped parallel prefetch.

use std::sync::{Arc, Weak};

use gpui::{App, BorrowAppContext, Global};
use wings_protocol::http_proxy::connection_identity_digest;
use wings_webview::PortalBridgeToWeb;

use crate::globals::ProtocolClientGlobal;
use crate::live_bridge_helpers::post_bridge_if_mounted;
use crate::upstream::GatewayPortalUpstream;
use crate::upstream::settings_cache::{CacheUpdate, SettingsCache};

const MAX_UPDATE_EVENTS: usize = 32;
const CACHE_UPDATED_EVENT: &str = "wings.settingsCacheUpdated";

struct SettingsCachePump {
    tx: async_channel::Sender<CacheUpdate>,
    _task: gpui::Task<()>,
    caches: Vec<Weak<SettingsCache>>,
}

impl Global for SettingsCachePump {}

impl Drop for SettingsCachePump {
    fn drop(&mut self) {
        for weak in &self.caches {
            if let Some(cache) = weak.upgrade() {
                cache.clear_on_update();
            }
        }
    }
}

fn ensure_pump(cache: &Arc<SettingsCache>, cx: &mut App) {
    if !cx.has_global::<SettingsCachePump>() {
        let (tx, rx) = async_channel::bounded::<CacheUpdate>(MAX_UPDATE_EVENTS);
        let task = cx.spawn(async move |cx| {
            while let Ok(upd) = rx.recv().await {
                cx.update(|cx| {
                    post_bridge_if_mounted(
                        cx,
                        PortalBridgeToWeb::NativeEvent {
                            name: CACHE_UPDATED_EVENT.to_owned(),
                            detail: upd.to_json(),
                        },
                    );
                });
            }
        });
        cx.set_global(SettingsCachePump {
            tx,
            _task: task,
            caches: Vec::new(),
        });
    }
    cx.update_global::<SettingsCachePump, _>(|pump, _| {
        pump.caches.retain(|w| w.strong_count() > 0);
        if pump.caches.iter().any(|w| w.as_ptr() == Arc::as_ptr(cache)) {
            return;
        }
        let tx = pump.tx.clone();
        cache.set_on_update(Arc::new(move |upd| {
            let _ = tx.try_send(upd);
        }));
        pump.caches.push(Arc::downgrade(cache));
    });
}

/// Prepares the host settings cache before a secondary `/settings` route opens.
/// Never called during speculative `make_ahead` hover opens.
pub(crate) fn prepare_open(
    upstream: &GatewayPortalUpstream,
    route: &str,
    profile: &str,
    connection_id: &str,
    cx: &mut App,
) {
    let base = route.split(['?', '#']).next().unwrap_or("");
    if base != "/settings" {
        return;
    }
    upstream.settings_cache.begin_visit();
    ensure_pump(&upstream.settings_cache, cx);
    seed_from_native_picker(upstream, cx);
    upstream.prefetch_settings_route(route, profile, connection_id);
}

fn seed_from_native_picker(upstream: &GatewayPortalUpstream, cx: &App) {
    let Some(conn) = upstream.active_connection() else {
        return;
    };
    let digest = connection_identity_digest(&conn);
    let Some(client_global) = cx.try_global::<ProtocolClientGlobal>() else {
        return;
    };
    let client = &client_global.0;
    if client.active_connection_digest() != Some(digest) {
        return;
    }
    if let Some((rev, bytes)) = client.unscoped_model_options_json() {
        upstream
            .settings_cache
            .seed_model_options(digest, client.profile(), rev, &bytes);
    }
}
