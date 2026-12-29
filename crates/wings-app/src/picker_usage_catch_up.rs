//! Fills in missing usage and late prices while the model picker is open, with at most
//! [`MAX_READS`] extra reads for both: they are in the same list, so one answer serves both.
//!
//! No event says that a reading arrived, so the open picker asks again. Nothing is read while it
//! is closed, and closing it drops a read that is still waiting.
use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, Context};
use wings_composer::model::ProviderUsageChip;
use wings_composer::model::model_picker_usage::compute_provider_usage_chip;
use wings_protocol::core::{CatalogProvider, Client, Phase};

use crate::globals::ProtocolClientGlobal;
use crate::live_client::LiveState;
use crate::workspace::WingsWorkspace;

/// Extra reads of the model list for one opening of the picker.
pub(super) const MAX_READS: usize = 2;
/// How long to wait before each of them. The gateway needs a moment to read the accounts.
pub(super) const DELAYS: [Duration; MAX_READS] = [Duration::from_secs(2), Duration::from_secs(8)];

/// The extra reads of the picker that is open now.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CatchUp {
    /// Changes when the picker opens or closes, which retires a waiting read.
    opening: u64,
    reads: usize,
    waiting: bool,
}

impl CatchUp {
    pub(super) fn restart(&mut self) {
        *self = Self {
            opening: self.opening.wrapping_add(1),
            ..Self::default()
        };
    }
}

/// What the heading of a login says about its usage, in the chat this window shows.
pub(super) fn usage_chip(
    c: &Client,
    l: &LiveState,
    row: &CatalogProvider,
    now_ms: u64,
) -> Option<ProviderUsageChip> {
    let counts = super::target_tab(c, l).is_none_or(|tab| row.usage_counts_in(&tab.chat));
    counts.then(|| compute_provider_usage_chip(row, now_ms))?
}

/// Whether prices are shown and the gateway said that some are still to come.
fn prices_late(ws: &WingsWorkspace, client: &Client) -> bool {
    ws.live.project_cache.picker.prefs.show_prices
        && client.model_catalog.iter().any(|p| p.pricing_pending)
}

fn incomplete(ws: &WingsWorkspace, cx: &Context<WingsWorkspace>) -> bool {
    cx.try_global::<ProtocolClientGlobal>()
        .is_some_and(|g| g.0.usage_missing() || prices_late(ws, &g.0))
}

/// Prices had time to arrive since the list was read, and a gateway that failed to send it may be
/// well again, so the opening asks at once.
pub(super) fn read_on_open(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if !ws.is_live_mode() || !cx.has_global::<ProtocolClientGlobal>() {
        return;
    }
    // In the chat this window shows: another window's agent has another list.
    let Some(saved) = ws.pin_picker_view(cx) else {
        return;
    };
    let client = &cx.global::<ProtocolClientGlobal>().0;
    if prices_late(ws, client) || client.models_outdated() {
        read(ws, cx);
    }
    WingsWorkspace::restore_picker_view(saved, cx);
}

/// Plans the next extra read of the open picker, if something is missing or too old.
pub(super) fn sync(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let state = ws.live.project_cache.picker.catch_up;
    if state.waiting || !ws.is_live_mode() {
        return;
    }
    let Some(delay) = DELAYS.get(state.reads).copied() else {
        return;
    };
    let Some(client) = cx.try_global::<ProtocolClientGlobal>().map(|g| &g.0) else {
        return;
    };
    if client.phase != Phase::Online || client.models_loading() {
        return;
    }
    if state.reads == 0 && client.usage_out_of_date(Instant::now()) {
        return read(ws, cx);
    }
    if !incomplete(ws, cx) {
        return;
    }
    ws.live.project_cache.picker.catch_up.waiting = true;
    cx.spawn(async move |weak, cx| {
        cx.background_executor().timer(delay).await;
        let _ = weak.update(cx, |ws, cx| {
            let now = &mut ws.live.project_cache.picker.catch_up;
            if now.opening != state.opening {
                return;
            }
            now.waiting = false;
            if incomplete(ws, cx) {
                read(ws, cx);
            }
        });
    })
    .detach();
}

fn read(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let sent = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
        let busy = g.0.models_loading();
        g.0.load_models();
        !busy && g.0.models_loading()
    });
    if sent {
        ws.live.project_cache.picker.catch_up.reads += 1;
    }
}

#[cfg(test)]
#[path = "picker_usage_catch_up_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "picker_usage_chat_tests.rs"]
mod chat_tests;

#[cfg(test)]
#[path = "picker_slow_tests.rs"]
mod slow_tests;
