//! Which account the pages' requests go to, and what is kept while its network is gone.

use std::sync::atomic::Ordering;

use wings_protocol::api::Connection;
use wings_protocol::http_proxy::{HttpProxyClient, clear_for_connection_change};

use super::{GatewayPortalUpstream, lock_or};

impl GatewayPortalUpstream {
    /// Workers can retain this adapter after the owning workspace is gone.
    pub(crate) fn close_window(&self) {
        self.window_closed.store(true, Ordering::Release);
        self.cancel_pending_connect();
    }

    /// Updates or clears the active gateway connection and its conditional-GET cache.
    pub fn set_connection(&self, connection: Option<Connection>) {
        let suspended = lock_or(&self.suspended).take();
        let next = connection
            .filter(|c| !c.url.trim().is_empty())
            .and_then(|c| HttpProxyClient::new(c).ok());
        let (prev, nc) = {
            let mut g = self.client.write().unwrap_or_else(|p| p.into_inner());
            let prev = std::mem::replace(&mut *g, next);
            (prev, g.as_ref().map(|c| c.connection().clone()))
        };
        let prev = prev.map(|c| c.connection().clone()).or(suspended);
        clear_for_connection_change(prev.as_ref(), nc.as_ref());
        self.library_index
            .on_connection_change(prev.as_ref(), nc.as_ref());
        self.end_connection();
        self.settings_cache.set_connection(nc.as_ref());
    }
    /// The network is gone, not the account: sends nothing more, but keeps the stored replies,
    /// so that the same account only asks what changed when it is back.
    pub fn suspend(&self) {
        let mut g = self.client.write().unwrap_or_else(|p| p.into_inner());
        if let Some(client) = g.take() {
            *lock_or(&self.suspended) = Some(client.connection().clone());
        }
        drop(g);
        self.library_index.on_suspend();
        self.end_connection();
    }

    fn end_connection(&self) {
        self.connection_epoch.fetch_add(1, Ordering::AcqRel);
        self.ws_tickets.revoke_all();
        self.direct_ws_tickets.revoke_all();
        self.ws_tunnels.cancel_all();
        lock_or(&self.connection_store).loaded = false;
        self.forget_defaults();
        self.settings_cache.forget();
    }
    pub(crate) fn set_own_connection_id(&self, id: &str) {
        self.defaults.set_own_id(id);
        self.settings_cache.set_own_id(id);
    }
    /// Call when the gateway went away: it may come back as another version.
    pub(crate) fn forget_defaults(&self) {
        self.defaults.forget();
    }
}
