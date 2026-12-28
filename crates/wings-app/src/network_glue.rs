//! Waking up and changing the network: the connection is checked or made again at once, not when
//! the next heartbeat fails.
//!
//! Hermes Desktop makes every connection again on both. Here one that still holds is kept: after
//! a short sleep, and when the way to the gateway is still the same.
use std::net::IpAddr;
use std::time::{Duration, Instant, SystemTime};

use gpui::{App, BorrowAppContext, Global};
use wings_protocol::core::Phase;
use wings_protocol::core::wake::{WakeAction, WakeSignal};
use wings_protocol::route::address_towards;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;

/// A change comes as a burst of notices.
const SETTLE: Duration = Duration::from_millis(200);

/// The address the connection to this gateway goes out from, once it is known.
#[derive(Default)]
struct Route(Option<(String, Option<IpAddr>)>);

impl Global for Route {}

pub fn install(cx: &mut App) {
    if !cx.has_global::<Pcg>() {
        return;
    }
    cx.set_global(Route::default());
    cx.update_global::<Pcg, _>(|g, _| g.0.note_awake(SystemTime::now(), Instant::now()));
    cx.on_system_wake(|cx| {
        let action =
            cx.update_global::<Pcg, _>(|g, _| g.0.woke_up(SystemTime::now(), Instant::now()));
        show(action, cx);
    })
    .detach();
    let (tx, rx) = async_channel::bounded::<()>(1);
    wings_platform::network::watch(move || {
        // One notice waiting is enough.
        !matches!(
            tx.try_send(()),
            Err(async_channel::TrySendError::Closed(()))
        )
    });
    cx.spawn(async move |cx| {
        while rx.recv().await.is_ok() {
            cx.background_executor().timer(SETTLE).await;
            let _ = rx.try_recv();
            check_route(cx).await;
        }
    })
    .detach();
}

async fn check_route(cx: &mut gpui::AsyncApp) {
    let Some(url) = cx.update(|cx| online_url(cx)) else {
        return;
    };
    let read = url.clone();
    let now = cx
        .background_executor()
        .spawn(async move { address_towards(&read) })
        .await;
    cx.update(|cx| apply(url, now, Instant::now(), cx));
}

fn online_url(cx: &App) -> Option<String> {
    cx.try_global::<Pcg>()?.0.gateway_url().map(str::to_owned)
}

fn apply(url: String, now: Option<IpAddr>, at: Instant, cx: &mut App) {
    // Without a way to the gateway there is nothing to try; the next notice comes with it.
    let Some(now) = now else {
        return;
    };
    let last = cx.global_mut::<Route>().0.replace((url.clone(), Some(now)));
    let moved = last.is_some_and(|(u, a)| u == url && a.is_some_and(|a| a != now));
    let action = cx.update_global::<Pcg, _>(|g, _| {
        if moved {
            g.0.route_changed(at)
        } else {
            g.0.handle_wake(WakeSignal::NetworkOnline, at)
        }
    });
    show(action, cx);
}

/// Remembers the way to a gateway once it is connected.
pub(crate) fn note_connected(cx: &mut App) {
    let client = &cx.global::<Pcg>().0;
    let Some(url) = client
        .gateway_url()
        .filter(|_| client.phase == Phase::Online)
    else {
        return;
    };
    let known = |r: &Route| r.0.as_ref().is_some_and(|(u, _)| u == url);
    if cx.try_global::<Route>().is_none_or(known) {
        return;
    }
    let url = url.to_owned();
    // Looked up once, whatever becomes of it: the next notice looks again.
    cx.set_global(Route(Some((url.clone(), None))));
    let read = url.clone();
    let found = cx
        .background_executor()
        .spawn(async move { address_towards(&read) });
    cx.spawn(async move |cx| {
        if let Some(address) = found.await {
            cx.update(|cx| {
                if let Some((u, known @ None)) = &mut cx.global_mut::<Route>().0
                    && *u == url
                {
                    *known = Some(address);
                }
            });
        }
    })
    .detach();
}

fn show(action: WakeAction, cx: &mut App) {
    if action != WakeAction::Reconnected {
        return;
    }
    for window in cx.windows() {
        if let Some(window) = window.downcast::<WingsWorkspace>() {
            let _ = window.update(cx, |ws, window, cx| {
                ws.live.last_retry_id = None;
                ws.sync_from_client(window, cx);
            });
        }
    }
}

#[cfg(test)]
#[path = "network_glue_tests.rs"]
mod tests;
