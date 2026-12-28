//! Closing the shared page for good: when it is due, what it still holds, and letting go of it.

use std::time::{Duration, Instant};

use super::WebViewHost;
use crate::backend::WebViewBackend;
use crate::embed::PortalEmbedServer;

/// `true` once the platform's web view object no longer exists.
pub type ReleaseWitness = Box<dyn Fn() -> bool>;

/// What a closed page would lose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldWork {
    /// A save is on its way.
    Write,
    /// Text was typed and not saved.
    Text,
    /// The page itself refuses to close.
    Refused,
}

impl HeldWork {
    fn from_page(said: &str) -> Option<Self> {
        match said {
            "" => None,
            "write" => Some(Self::Write),
            "text" => Some(Self::Text),
            _ => Some(Self::Refused),
        }
    }
    /// Plain words for the log.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Write => "a save is running",
            Self::Text => "unsaved text",
            Self::Refused => "the page refuses to close",
        }
    }
}

const HOLDS_WORK_SCRIPT: &str = "(function(){try{return window.__wingsHoldsWork?String(window.__wingsHoldsWork()):\"\"}catch(_){return \"\"}})()";

impl WebViewHost {
    /// Whether a page is mounted that no window shows.
    pub fn is_hidden(&self) -> bool {
        self.slot.is_some() && !self.active
    }
    /// Asks the page what closing it would lose: `None` for nothing. A page that cannot run the
    /// question, because its process is gone or it never loaded, holds nothing.
    pub fn ask_holds_work(&mut self, answer: impl FnOnce(Option<HeldWork>) + 'static) {
        let Some(slot) = &mut self.slot else {
            return answer(None);
        };
        slot.backend.evaluate_script(
            HOLDS_WORK_SCRIPT,
            Box::new(move |result| answer(HeldWork::from_page(&result.unwrap_or_default()))),
        );
    }
    /// Watches the mounted web view object without keeping it alive.
    pub fn release_witness(&self) -> Option<ReleaseWitness> {
        self.slot.as_ref()?.backend.inner.release_witness()
    }
    /// Drops a page that has been hidden for `ttl`.
    pub fn evict_idle(&mut self, now: Instant, ttl: Duration) -> bool {
        if ttl.is_zero() || !self.is_hidden() {
            return false;
        }
        self.hidden_since
            .is_some_and(|since| now.saturating_duration_since(since) >= ttl)
            && self.force_evict()
    }
    /// Drops the mounted backend, `NativeView`, and any attached [`PortalEmbedServer`].
    pub fn force_evict(&mut self) -> bool {
        let Some(mut slot) = self.slot.take() else {
            drop_embed_server(self.embed_server.take());
            self.synced_load_seq = 0;
            return false;
        };
        self.next_generation = self
            .next_generation
            .max(slot.backend.generation.saturating_add(1));
        self.synced_load_seq = 0;
        // Drop the NativeView before the backend so AppKit detaches it while
        // teardown runs cleanly, then retire any running embed server off-thread.
        drop(slot.native_view.take());
        drop(slot.backend);
        drop_embed_server(self.embed_server.take());
        self.active = false;
        self.hidden_since = None;
        self.dirty = false;
        self.dirty_reasons.clear();
        self.outbound_queue.clear();
        true
    }
}

struct StopGuard;
impl Drop for StopGuard {
    fn drop(&mut self) {
        crate::embed::server::STOPPING_SERVERS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

pub(super) fn drop_embed_server(server: Option<PortalEmbedServer>) {
    let Some(server) = server else { return };
    server.revoke_scope();
    if server.is_running() && server.is_sole_owner() {
        crate::embed::server::STOPPING_SERVERS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let guard = StopGuard;
        let _ = std::thread::Builder::new()
            .name("wings-embed-stop".into())
            .spawn(move || {
                let _guard = guard;
                drop(server);
            });
    }
}
impl Drop for WebViewHost {
    fn drop(&mut self) {
        let _ = self.force_evict();
    }
}
